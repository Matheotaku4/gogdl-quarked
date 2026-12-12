//! GOG playtime: read the sessions Galaxy publishes, and publish a finished
//! session so the GOG profile stays up to date.

use crate::client::GogClient;
use crate::error::{Error, Result};
use crate::http::{check_status, read_json, read_text, MAX_JSON};
use crate::paths::validate_product_id;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, AUTHORIZATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

/// A finished play session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaytimeSession {
    /// Session start, Unix seconds.
    pub session_date: i64,
    /// Session length in whole minutes.
    pub minutes: u64,
}

/// Total playtime read from GOG.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaytimeReport {
    /// Product id.
    pub product_id: String,
    /// Total seconds.
    pub seconds: u64,
    /// Total whole minutes.
    pub minutes: u64,
    /// Number of sessions read, when GOG publishes a list.
    pub sessions: usize,
}

impl GogClient {
    /// Total playtime published by GOG for this account.
    pub fn playtime(&self, product_id: &str) -> Result<PlaytimeReport> {
        validate_product_id(product_id)?;
        let token = self.auth.token()?;
        let user_id = self.auth.user_id()?;
        let client_url = format!(
            "{}/clients/{product_id}/users/{user_id}/sessions",
            self.endpoints.gameplay
        );
        let game_url = format!(
            "{}/games/{product_id}/users/{user_id}/sessions",
            self.endpoints.gameplay
        );
        let mut last_error = None;
        let mut empty_report = None;
        for url in [client_url, game_url] {
            let response = self
                .http
                .client()
                .get(url)
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header(ACCEPT, "application/json")
                .header(ACCEPT_ENCODING, "identity")
                .header("X-Gog-Lc", &self.locale)
                .send()?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                last_error = Some(Error::NotFound("GOG has no playtime session".to_string()));
                continue;
            }
            let response = check_status(response, "playtime")?;
            let value: Value = read_json(response, "playtime")?;
            let report = parse_playtime(&value, product_id)?;
            if report.seconds > 0 {
                return Ok(report);
            }
            empty_report = Some(report);
        }
        // Some games only publish playtime on the public profile page.
        match self.profile_playtime(product_id, &token, &user_id) {
            Ok(seconds) => {
                return Ok(PlaytimeReport {
                    product_id: product_id.to_string(),
                    seconds,
                    minutes: seconds / 60,
                    sessions: 0,
                });
            }
            Err(error) => {
                if last_error.is_none() {
                    last_error = Some(error);
                }
            }
        }
        if let Some(report) = empty_report {
            return Ok(report);
        }
        Err(last_error.unwrap_or_else(|| Error::NotFound("GOG has no playtime".to_string())))
    }

    fn profile_playtime(&self, product_id: &str, token: &str, user_id: &str) -> Result<u64> {
        let profile_url = format!("{}/users/{user_id}", self.endpoints.users);
        let response = self
            .http
            .client()
            .get(profile_url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity")
            .send()?;
        let response = check_status(response, "GOG profile")?;
        let body = read_text(response, MAX_JSON, "GOG profile")?;
        let profile: Value = serde_json::from_str(&body)
            .map_err(|error| Error::Invalid(format!("GOG profile: {error}")))?;
        let username = profile
            .get("username")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| Error::Invalid("GOG profile has no username".to_string()))?;
        let mut url = Url::parse("https://www.gog.com/u/")
            .map_err(|error| Error::Invalid(format!("profile URL: {error}")))?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::Invalid("profile URL is not hierarchical".to_string()))?;
            segments.push(username).push("game").push(product_id);
        }
        let response = self
            .http
            .client()
            .get(url.as_str())
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Gog-Lc", &self.locale)
            .send()?;
        let response = check_status(response, "GOG playtime profile")?;
        let body = read_text(response, MAX_JSON, "GOG playtime profile")?;
        parse_profile_playtime(&body, user_id)
    }

    /// Publish a finished session. Sessions shorter than one minute are not
    /// published, which matches Heroic and Galaxy.
    pub fn post_playtime_session(
        &self,
        product_id: &str,
        session_date: i64,
        seconds: u64,
    ) -> Result<Option<PlaytimeSession>> {
        validate_product_id(product_id)?;
        let Some((session_date, minutes)) = playtime_payload(session_date, seconds) else {
            return Ok(None);
        };
        let token = self.auth.token()?;
        let user_id = self.auth.user_id()?;
        let url = format!(
            "{}/games/{product_id}/users/{user_id}/sessions",
            self.endpoints.gameplay
        );
        let response = self
            .http
            .client()
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Gog-Lc", &self.locale)
            .json(&serde_json::json!({"session_date": session_date, "time": minutes}))
            .send()?;
        check_status(response, "playtime session")?;
        Ok(Some(PlaytimeSession {
            session_date,
            minutes,
        }))
    }
}

/// Convert a duration into the payload GOG accepts.
pub fn playtime_payload(session_date: i64, seconds: u64) -> Option<(i64, u64)> {
    let minutes = seconds / 60;
    (minutes > 0 && session_date > 0).then_some((session_date, minutes))
}

fn parse_profile_playtime(html: &str, user_id: &str) -> Result<u64> {
    let marker = "matchedGameStats = ";
    let start = html
        .find(marker)
        .map(|index| index + marker.len())
        .ok_or_else(|| Error::NotFound("GOG has no playtime on this profile".to_string()))?;
    let rest = &html[start..];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;
    for (index, character) in rest.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(index + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end.ok_or_else(|| Error::Invalid("GOG playtime JSON is truncated".to_string()))?;
    let root: Value = serde_json::from_str(&rest[..end])
        .map_err(|error| Error::Invalid(format!("GOG playtime JSON: {error}")))?;
    let stats = root
        .get(user_id)
        .ok_or_else(|| Error::NotFound("GOG has no playtime for this account".to_string()))?;
    let minutes = match stats {
        Value::Object(map) => map.get("playtime").and_then(Value::as_u64).unwrap_or(0),
        Value::Array(items) => items
            .iter()
            .find_map(|item| item.get("playtime").and_then(Value::as_u64))
            .unwrap_or(0),
        _ => 0,
    };
    Ok(minutes.saturating_mul(60))
}

fn parse_playtime(value: &Value, product_id: &str) -> Result<PlaytimeReport> {
    for pointer in ["/total_time", "/totalTime", "/playtime", "/total_playtime"] {
        if let Some(seconds) = value.pointer(pointer).and_then(Value::as_u64) {
            return Ok(PlaytimeReport {
                product_id: product_id.to_string(),
                seconds,
                minutes: seconds / 60,
                sessions: 0,
            });
        }
    }
    let entries = value
        .get("items")
        .or_else(|| value.get("sessions"))
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .ok_or_else(|| Error::Invalid("playtime response has no sessions".to_string()))?;
    let mut seconds = 0u64;
    for entry in entries {
        if let Some(value) = entry.get("seconds").and_then(Value::as_u64) {
            seconds = seconds.saturating_add(value);
            continue;
        }
        if let Some(value) = entry.get("duration").and_then(Value::as_u64) {
            seconds = seconds.saturating_add(value);
            continue;
        }
        if let Some(minutes) = entry
            .get("time")
            .or_else(|| entry.get("time_minutes"))
            .or_else(|| entry.get("playtime"))
            .and_then(Value::as_u64)
        {
            seconds = seconds.saturating_add(minutes.saturating_mul(60));
        }
    }
    Ok(PlaytimeReport {
        product_id: product_id.to_string(),
        seconds,
        minutes: seconds / 60,
        sessions: entries.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_are_summed_in_minutes_and_seconds() {
        let value = serde_json::json!({
            "items": [
                {"session_date": 1700000000i64, "time": 90},
                {"seconds": 45},
                {"duration": 30}
            ]
        });
        let report = parse_playtime(&value, "1").unwrap();
        assert_eq!(report.seconds, 90 * 60 + 45 + 30);
        assert_eq!(report.minutes, (90 * 60 + 75) / 60);
        assert_eq!(report.sessions, 3);
    }

    #[test]
    fn profile_playtime_reads_object_and_array_forms() {
        let object =
            r#"<script>window.profilesData.matchedGameStats = {"42":{"playtime":90}};</script>"#;
        assert_eq!(parse_profile_playtime(object, "42").unwrap(), 5400);
        let array = r#"matchedGameStats = {"42":[{"playtime":30}]}"#;
        assert_eq!(parse_profile_playtime(array, "42").unwrap(), 1800);
        assert!(parse_profile_playtime("<html></html>", "42").is_err());
    }

    #[test]
    fn short_sessions_are_not_published() {
        assert_eq!(playtime_payload(1_700_000_000, 59), None);
        assert_eq!(playtime_payload(0, 3600), None);
        assert_eq!(
            playtime_payload(1_700_000_000, 125),
            Some((1_700_000_000, 2))
        );
    }
}
