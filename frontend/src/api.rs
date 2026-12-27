//! Typed client for the existing Axum JSON API (`/api/*`, `/health`).
//!
//! All requests use same-origin credentials so the `session_id` cookie set by
//! the backend is sent, exactly like the previous `fetch(..., { credentials:
//! 'same-origin' })` calls.

use gloo_net::http::{Request, RequestBuilder, Response};
use serde::{de::DeserializeOwned, Serialize};
use web_sys::RequestCredentials;

use crate::models::{
    station_id, AdminStats, AppConfig, Country, FavoritePayload, FavoritesResponse, Language,
    Station, Tag, User,
};

fn with_same_origin_credentials(request: RequestBuilder) -> RequestBuilder {
    request.credentials(RequestCredentials::SameOrigin)
}

async fn decode_json<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    response
        .json()
        .await
        .map_err(|e| format!("Bad response: {e}"))
}

async fn get_json<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = with_same_origin_credentials(Request::get(path))
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    if !response.ok() {
        if response.status() == 401 || response.status() == 403 {
            return Err("unauthorized".to_string());
        }
        return Err(format!("Request failed: {}", response.status()));
    }
    decode_json(response).await
}

async fn post_json<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> Result<T, String> {
    let request = with_same_origin_credentials(Request::post(path))
        .json(body)
        .map_err(|e| format!("Bad request: {e}"))?;
    let response = request
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    if !response.ok() {
        let status = response.status();
        let message = response
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| format!("Request failed: {status}"));
        return Err(message);
    }
    decode_json(response).await
}

async fn post_empty(path: &str) -> Result<serde_json::Value, String> {
    let response = with_same_origin_credentials(Request::post(path))
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    if !response.ok() {
        return Err(format!("Request failed: {}", response.status()));
    }
    decode_json(response).await
}

fn encode(value: &str) -> String {
    // Minimal percent-encoding for query/path segments.
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn fetch_all_stations() -> Result<Vec<Station>, String> {
    get_json("/api/stations").await
}

pub async fn fetch_popular() -> Result<Vec<Station>, String> {
    get_json("/api/popular").await
}

/// Upstream ordering for the Featured sort mode (most-voted first). Only
/// sent when requested: the fetched set differs, so Featured needs its own
/// fetch rather than a client-side re-sort of the default page.
const FEATURED_ORDER: &str = "&order=votes&reverse=true";

/// Fetch a station list for the Featured sort mode, falling back to the
/// plain (unordered) variant when the votes-ordered fetch fails. Featured is
/// only a sort mode — the plain set is still votes-sorted for display — so
/// an upstream hiccup on the ordering must not fail the whole view. Auth
/// failures always propagate so the UI locks instead of showing fallback rows.
async fn get_stations_featured_fallback(
    plain_path: &str,
    featured_path: &str,
    featured: bool,
) -> Result<Vec<Station>, String> {
    if !featured {
        return get_json(plain_path).await;
    }
    match get_json(featured_path).await {
        Ok(stations) => Ok(stations),
        Err(e) if e == "unauthorized" => Err(e),
        Err(_) => get_json(plain_path).await,
    }
}

/// Catalog-wide name search (used by All stations, where the search box must
/// reach stations beyond the fetched list).
pub async fn fetch_stations_by_name(name: &str, featured: bool) -> Result<Vec<Station>, String> {
    let plain = format!("/api/search?q={}", encode(name));
    let featured_path = format!("{plain}{FEATURED_ORDER}");
    get_stations_featured_fallback(&plain, &featured_path, featured).await
}

/// Stations ordered by votes descending (the Featured fetch for All stations
/// and Popular, where the backend's click-ordered popular list does not fit).
pub async fn fetch_stations_by_votes() -> Result<Vec<Station>, String> {
    get_stations_featured_fallback(
        "/api/stations",
        "/api/stations?order=votes&reverse=true",
        true,
    )
    .await
}

pub async fn fetch_stations_by_country(
    country: &str,
    featured: bool,
) -> Result<Vec<Station>, String> {
    let plain = format!("/api/stations?country={}", encode(country));
    let featured_path = format!("{plain}{FEATURED_ORDER}");
    get_stations_featured_fallback(&plain, &featured_path, featured).await
}

pub async fn fetch_stations_by_language(
    language: &str,
    featured: bool,
) -> Result<Vec<Station>, String> {
    let plain = format!("/api/stations?language={}", encode(language));
    let featured_path = format!("{plain}{FEATURED_ORDER}");
    get_stations_featured_fallback(&plain, &featured_path, featured).await
}

pub async fn fetch_stations_by_tag(tag: &str, featured: bool) -> Result<Vec<Station>, String> {
    let plain = format!("/api/stations?tag={}", encode(&tag.to_lowercase()));
    let featured_path = format!("{plain}{FEATURED_ORDER}");
    get_stations_featured_fallback(&plain, &featured_path, featured).await
}

/// Stations matching any of `tags` (the `tag:` search syntax is any-of),
/// fetched per tag and deduped by station id. A failed tag fetch only fails
/// the whole search when no tag succeeded; auth rejections always propagate
/// so the UI locks instead of showing partial results.
pub async fn fetch_stations_by_tags(
    tags: &[String],
    featured: bool,
) -> Result<Vec<Station>, String> {
    let mut merged = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut first_error: Option<String> = None;
    let mut succeeded = false;
    for tag in tags {
        match fetch_stations_by_tag(tag, featured).await {
            Ok(stations) => {
                succeeded = true;
                for station in stations {
                    let key = station_id(&station).unwrap_or_else(|| {
                        format!(
                            "{}|{}",
                            station.name,
                            station.url_resolved.as_deref().unwrap_or_default()
                        )
                    });
                    if seen.insert(key) {
                        merged.push(station);
                    }
                }
            }
            Err(e) if e == "unauthorized" => return Err(e),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if !succeeded {
        if let Some(e) = first_error {
            return Err(e);
        }
    }
    Ok(merged)
}

pub async fn fetch_station_by_id(id: &str) -> Result<Station, String> {
    get_json(&format!("/api/station/{}", encode(id))).await
}

pub async fn fetch_countries() -> Result<Vec<Country>, String> {
    get_json("/api/countries").await
}

pub async fn fetch_languages() -> Result<Vec<Language>, String> {
    get_json("/api/languages").await
}

/// Curated genre catalog (canonical genres + Variety bucket).
pub async fn fetch_genres() -> Result<Vec<Tag>, String> {
    get_json("/api/genres").await
}

/// Stations for a curated genre bucket (canonical name or Variety).
pub async fn fetch_stations_by_genre(genre: &str) -> Result<Vec<Station>, String> {
    get_json(&format!("/api/stations?genre={}", encode(genre))).await
}

pub async fn fetch_me() -> Result<User, String> {
    get_json("/api/me").await
}

pub async fn fetch_config() -> Result<AppConfig, String> {
    get_json("/api/config").await
}

pub async fn fetch_admin_stats() -> Result<AdminStats, String> {
    get_json("/api/admin/stats").await
}

pub async fn heartbeat(station: Option<&str>) -> Result<(), String> {
    let _: serde_json::Value =
        post_json("/api/heartbeat", &serde_json::json!({ "station": station })).await?;
    Ok(())
}

pub async fn login(username: &str, password: &str) -> Result<User, String> {
    post_json(
        "/api/login",
        &serde_json::json!({ "username": username, "password": password }),
    )
    .await
}

pub async fn logout() -> Result<(), String> {
    let _ = post_empty("/api/logout").await;
    Ok(())
}

pub async fn create_user(username: &str, password: &str, role: &str) -> Result<User, String> {
    post_json(
        "/api/users",
        &serde_json::json!({ "username": username, "password": password, "role": role }),
    )
    .await
}

pub async fn change_password(old_password: &str, new_password: &str) -> Result<(), String> {
    let _: serde_json::Value = post_json(
        "/api/change-password",
        &serde_json::json!({ "old_password": old_password, "new_password": new_password }),
    )
    .await?;
    Ok(())
}

pub async fn fetch_favorites() -> Result<FavoritesResponse, String> {
    get_json("/api/favorites").await
}

pub async fn toggle_favorite(payload: &FavoritePayload) -> Result<FavoritesResponse, String> {
    post_json("/api/favorites/toggle", payload).await
}

pub async fn update_favorite(payload: &FavoritePayload) -> Result<FavoritesResponse, String> {
    post_json("/api/favorites/update", payload).await
}
