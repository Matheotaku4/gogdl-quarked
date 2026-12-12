//! Owned GOG library.

use crate::client::GogClient;
use crate::error::{Error, Result};
use crate::http::{read_json, read_text, MAX_JSON};
use crate::models::LibraryGame;
use serde_json::Value;
use url::Url;

const BATCH: usize = 50;
const MAX_PAGES: u32 = 200;

pub(crate) fn fetch_owned_ids(client: &GogClient) -> Result<Vec<String>> {
    let token = client.auth.token()?;
    let url = format!("{}/user/data/games", client.endpoints.embed);
    let response = client.http.get(&url, Some(&token), "application/json")?;
    let response = crate::http::check_status(response, "owned games")?;
    let body = read_text(response, MAX_JSON, "owned games")?;
    parse_owned_ids(&body)
}

pub(crate) fn fetch_library(client: &GogClient) -> Result<Vec<LibraryGame>> {
    let ids = match fetch_owned_ids(client) {
        Ok(ids) if !ids.is_empty() => ids,
        Ok(_) => return Err(Error::NotFound("GOG returned an empty library".to_string())),
        Err(error) if error.is_auth() => return Err(error),
        Err(_) => return filtered_products(client),
    };
    let token = client.auth.token()?;
    let mut games = Vec::with_capacity(ids.len());
    for batch in ids.chunks(BATCH) {
        let mut url = Url::parse(&format!("{}/products", client.endpoints.api))
            .map_err(|error| Error::Invalid(format!("library URL: {error}")))?;
        url.query_pairs_mut()
            .append_pair("ids", &batch.join(","))
            .append_pair("locale", &client.locale);
        let response = client
            .http
            .get(url.as_str(), Some(&token), "application/json")?;
        let response = crate::http::check_status(response, "GOG product details")?;
        let value: Value = read_json(response, "GOG product details")?;
        games.extend(parse_products(&value));
    }
    normalize(&mut games);
    if games.is_empty() {
        return Err(Error::NotFound(
            "GOG returned no usable game for this account".to_string(),
        ));
    }
    Ok(games)
}

fn filtered_products(client: &GogClient) -> Result<Vec<LibraryGame>> {
    let token = client.auth.token()?;
    let mut games = Vec::new();
    let mut page = 1;
    loop {
        let url = format!(
            "{}/account/getFilteredProducts?mediaType=1&page={page}",
            client.endpoints.embed
        );
        let response = client.http.get(&url, Some(&token), "application/json")?;
        let response = crate::http::check_status(response, "GOG library page")?;
        let value: Value = read_json(response, "GOG library page")?;
        let entries = value
            .get("products")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Invalid("library page has no products".to_string()))?;
        for entry in entries {
            let Some(game) = parse_product(entry) else {
                continue;
            };
            games.push(game);
        }
        let total_pages = value.get("totalPages").and_then(Value::as_u64).unwrap_or(1);
        if u64::from(page) >= total_pages || page >= MAX_PAGES || entries.is_empty() {
            break;
        }
        page += 1;
    }
    normalize(&mut games);
    if games.is_empty() {
        return Err(Error::NotFound("GOG library is empty".to_string()));
    }
    Ok(games)
}

pub(crate) fn parse_owned_ids(body: &str) -> Result<Vec<String>> {
    let root: Value = serde_json::from_str(body)
        .map_err(|error| Error::Invalid(format!("owned games: {error}")))?;
    let owned = root
        .get("owned")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Invalid("owned games response has no owned list".to_string()))?;
    let mut ids = Vec::with_capacity(owned.len());
    for entry in owned {
        let id = match entry {
            Value::Number(number) => number.to_string(),
            Value::String(text) => text.clone(),
            _ => continue,
        };
        if id.len() <= 32 && id.bytes().all(|byte| byte.is_ascii_digit()) && !id.is_empty() {
            ids.push(id);
        }
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn parse_products(value: &Value) -> Vec<LibraryGame> {
    let entries = match value {
        Value::Array(entries) => entries.as_slice(),
        Value::Object(map) => map
            .get("products")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        _ => &[],
    };
    entries.iter().filter_map(parse_product).collect()
}

fn parse_product(entry: &Value) -> Option<LibraryGame> {
    let id = match entry.get("id")? {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => return None,
    };
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let title = entry.get("title")?.as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    if entry
        .get("isMovie")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let game_type = entry
        .get("game_type")
        .or_else(|| entry.get("gameType"))
        .and_then(Value::as_str)
        .unwrap_or("game")
        .to_ascii_lowercase();
    if game_type == "dlc" {
        return None;
    }
    let cover_url = entry
        .get("images")
        .and_then(|images| images.get("cover"))
        .or_else(|| entry.get("coverVertical"))
        .or_else(|| entry.get("cover_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| {
            if url.starts_with("//") {
                format!("https:{url}")
            } else {
                url.to_string()
            }
        });
    Some(LibraryGame {
        id,
        title: title.to_string(),
        cover_url,
        game_type,
    })
}

fn normalize(games: &mut Vec<LibraryGame>) {
    games.sort_by(|left, right| {
        left.title
            .to_lowercase()
            .cmp(&right.title.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    games.dedup_by(|left, right| left.id == right.id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_ids_are_numbers_or_strings() {
        let ids = parse_owned_ids(r#"{"owned":[1207658695,"1444826419","1444826419",null,"x"]}"#)
            .unwrap();
        assert_eq!(ids, vec!["1207658695", "1444826419"]);
    }

    #[test]
    fn products_skip_dlc_and_movies() {
        let value = serde_json::json!([
            {"id": 1, "title": "Game", "game_type": "game", "images": {"cover": "//img/cover.jpg"}},
            {"id": 2, "title": "DLC", "game_type": "dlc"},
            {"id": 3, "title": "Movie", "isMovie": true},
            {"id": "4", "title": "Pack", "gameType": "pack", "coverVertical": "https://img/pack.jpg"}
        ]);
        let games = parse_products(&value);
        assert_eq!(games.len(), 2);
        assert_eq!(games[0].cover_url.as_deref(), Some("https://img/cover.jpg"));
        assert_eq!(games[1].game_type, "pack");
    }
}
