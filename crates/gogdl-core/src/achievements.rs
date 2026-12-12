//! GOG achievements. The API is the same one Heroic and Quark use.

use crate::client::GogClient;
use crate::clock::{format_rfc3339, now_epoch};
use crate::error::{Error, Result};
use crate::http::{check_status, read_json};
use crate::paths::validate_product_id;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, AUTHORIZATION};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One achievement.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Achievement {
    /// Stable key used by Galaxy, e.g. `ACH_WIN_THE_GAME`.
    pub key: String,
    /// Numeric achievement id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Description.
    pub description: String,
    /// True when unlocked.
    pub unlocked: bool,
    /// Raw unlock date.
    pub unlocked_at: Option<String>,
    /// Rarity in percent, when published.
    pub rarity: Option<f64>,
    /// Icon URL for the current state.
    pub icon_url: Option<String>,
    /// Hidden until unlocked.
    pub hidden: bool,
    /// Progress from 0.0 to 1.0, when published.
    pub progress: f64,
}

/// Achievement list for one product.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AchievementList {
    /// Product id.
    pub product_id: String,
    /// Number of returned achievements (hidden locked ones excluded).
    pub total: u32,
    /// Number unlocked.
    pub unlocked: u32,
    /// Number hidden by GOG.
    pub hidden: u32,
    /// Rows.
    pub items: Vec<Achievement>,
}

/// Request to unlock an achievement.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AchievementUnlock {
    /// Key, name or numeric id.
    pub query: String,
    /// Unix timestamp to publish. Defaults to now.
    pub date: Option<i64>,
}

/// Result of an unlock request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum UnlockOutcome {
    /// Newly unlocked.
    Unlocked {
        /// Achievement id.
        id: String,
        /// Display name.
        name: String,
    },
    /// Already unlocked before this request.
    AlreadyUnlocked {
        /// Achievement id.
        id: String,
        /// Display name.
        name: String,
    },
}

impl GogClient {
    /// Read the achievements of a product. Hidden locked achievements are
    /// omitted, as on the GOG web page.
    pub fn achievements(&self, product_id: &str) -> Result<AchievementList> {
        let all = self.achievements_raw(product_id)?;
        let hidden = all.iter().filter(|achievement| achievement.hidden).count() as u32;
        let visible: Vec<Achievement> = all
            .into_iter()
            .filter(|achievement| !achievement.hidden || achievement.unlocked)
            .collect();
        let unlocked = visible
            .iter()
            .filter(|achievement| achievement.unlocked)
            .count() as u32;
        Ok(AchievementList {
            product_id: product_id.to_string(),
            total: visible.len() as u32,
            unlocked,
            hidden,
            items: visible,
        })
    }

    /// Unlock by key, name or numeric id, using the current time.
    pub fn unlock_achievement(&self, product_id: &str, query: &str) -> Result<UnlockOutcome> {
        self.unlock_achievement_at(product_id, query, now_epoch())
    }

    /// Unlock by key, name or numeric id at a chosen time.
    pub fn unlock_achievement_at(
        &self,
        product_id: &str,
        query: &str,
        epoch: i64,
    ) -> Result<UnlockOutcome> {
        validate_product_id(product_id)?;
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::Invalid("achievement query is empty".to_string()));
        }
        let achievements = self.achievements_raw(product_id)?;
        let found = achievements.iter().find(|achievement| {
            achievement.id.eq_ignore_ascii_case(query)
                || achievement.key.eq_ignore_ascii_case(query)
                || achievement.name.eq_ignore_ascii_case(query)
        });
        let achievement = found
            .ok_or_else(|| Error::NotFound(format!("achievement {query} is not listed by GOG")))?;
        if achievement.unlocked {
            return Ok(UnlockOutcome::AlreadyUnlocked {
                id: achievement.id.clone(),
                name: achievement.name.clone(),
            });
        }
        let token = self.auth.token()?;
        let user_id = self.auth.user_id()?;
        let url = format!(
            "{}/clients/{product_id}/users/{user_id}/achievements/{}",
            self.endpoints.gameplay, achievement.id
        );
        let response = self
            .http
            .client()
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Gog-Lc", &self.locale)
            .json(&serde_json::json!({"date_unlocked": format_rfc3339(epoch)}))
            .send()?;
        if response.status() == StatusCode::FORBIDDEN {
            return Err(Error::Refused(
                "GOG refused the achievement unlock (HTTP 403); GOG normally accepts unlocks during a game session"
                    .to_string(),
            ));
        }
        check_status(response, "achievement unlock")?;
        Ok(UnlockOutcome::Unlocked {
            id: achievement.id.clone(),
            name: achievement.name.clone(),
        })
    }

    fn achievements_raw(&self, product_id: &str) -> Result<Vec<Achievement>> {
        validate_product_id(product_id)?;
        let token = self.auth.token()?;
        let user_id = self.auth.user_id()?;
        let url = format!(
            "{}/clients/{product_id}/users/{user_id}/achievements",
            self.endpoints.gameplay
        );
        let response = self
            .http
            .client()
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Gog-Lc", &self.locale)
            .send()?;
        let response = check_status(response, "achievements")?;
        let value: Value = read_json(response, "achievements")?;
        Ok(parse_achievements(&value))
    }
}

fn parse_achievements(value: &Value) -> Vec<Achievement> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    let mut output = Vec::with_capacity(items.len());
    for item in items {
        let key = text(item, &["achievement_key", "achievementKey"]);
        let name = text(item, &["name", "title"]);
        if key.is_empty() && name.is_empty() {
            continue;
        }
        let id = value_text(
            item.get("achievement_id")
                .or_else(|| item.get("achievementId")),
        );
        let unlocked_at = match item
            .get("date_unlocked")
            .or_else(|| item.get("dateUnlocked"))
        {
            Some(Value::String(value)) if !value.trim().is_empty() => Some(value.clone()),
            Some(Value::Number(value)) => Some(value.to_string()),
            _ => None,
        };
        let unlocked = unlocked_at.is_some();
        let hidden = !item.get("visible").and_then(Value::as_bool).unwrap_or(true);
        let rarity = item.get("rarity").and_then(parse_percent);
        let icon_url = item
            .get(if unlocked {
                "image_url_unlocked"
            } else {
                "image_url_locked"
            })
            .or_else(|| item.get("image_url_unlocked"))
            .or_else(|| item.get("image_url_locked"))
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            .map(str::to_string);
        let progress = item
            .get("progress")
            .and_then(Value::as_f64)
            .map(|value| if value > 1.0 { value / 100.0 } else { value })
            .unwrap_or(if unlocked { 1.0 } else { 0.0 })
            .clamp(0.0, 1.0);
        output.push(Achievement {
            key: if key.is_empty() { name.clone() } else { key },
            id,
            name: if name.is_empty() {
                "Hidden achievement".to_string()
            } else {
                name
            },
            description: text(item, &["description"]),
            unlocked,
            unlocked_at,
            rarity,
            icon_url,
            hidden,
            progress,
        });
    }
    output
}

fn text(item: &Value, names: &[&str]) -> String {
    names
        .iter()
        .find_map(|name| item.get(*name).and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn value_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn parse_percent(value: &Value) -> Option<f64> {
    let value = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim_end_matches('%').parse::<f64>().ok()?,
        _ => return None,
    };
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return None;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_locked_achievements_are_filtered_by_the_public_list() {
        let value = serde_json::json!({
            "items": [
                {"achievement_key": "A", "achievement_id": 1, "name": "Visible", "visible": true, "date_unlocked": null, "rarity": 0.5},
                {"achievement_key": "B", "achievement_id": "2", "name": "Secret", "visible": false},
                {"achievement_key": "C", "achievement_id": 3, "name": "Done", "visible": false, "date_unlocked": "2025-01-01T00:00:00+00:00"}
            ]
        });
        let all = parse_achievements(&value);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].rarity, Some(0.5));
        let visible: Vec<_> = all
            .iter()
            .filter(|achievement| !achievement.hidden || achievement.unlocked)
            .collect();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[1].name, "Done");
    }
}
