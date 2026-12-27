//! Shared data models matching the Axum backend JSON API.
//!
//! Deserializers are intentionally tolerant (numbers vs. strings, string vs.
//! array) so favorites persisted by older clients keep loading.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

fn opt_bool<'de, D>(d: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Bool(b) => Ok(Some(b)),
        serde_json::Value::Number(n) => Ok(n.as_i64().map(|i| i != 0)),
        _ => Ok(None),
    }
}

fn opt_stringy_u32<'de, D>(d: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Number(n) => Ok(n.as_u64().and_then(|x| u32::try_from(x).ok())),
        serde_json::Value::String(s) => {
            // Accept both plain numbers and display strings like "128 kbps".
            let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
            Ok(digits.parse().ok())
        }
        _ => Ok(None),
    }
}

fn opt_string_or_array<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::String(s) => Ok(Some(s)),
        serde_json::Value::Array(items) => Ok(Some(
            items
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
                .join(","),
        )),
        _ => Ok(None),
    }
}

/// Station as returned by `/api/stations`, `/api/popular`, `/api/search`, ...
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Station {
    #[serde(default)]
    pub changeuuid: Option<String>,
    #[serde(default)]
    pub stationuuid: String,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub url_resolved: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default, deserialize_with = "opt_string_or_array")]
    pub tags: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub countrycode: Option<String>,
    #[serde(default)]
    pub iso_3166_1: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default, deserialize_with = "opt_bool")]
    pub lastcheckok: Option<bool>,
    #[serde(default, deserialize_with = "opt_stringy_u32")]
    pub bitrate: Option<u32>,
    #[serde(default, deserialize_with = "opt_stringy_u32")]
    pub votes: Option<u32>,
    #[serde(default, deserialize_with = "opt_stringy_u32")]
    pub clickcount: Option<u32>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default, deserialize_with = "opt_bool")]
    pub has_https: Option<bool>,
    #[serde(default, deserialize_with = "opt_bool")]
    pub ssl_error: Option<bool>,
    #[serde(default)]
    pub genre: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Favorite {
    #[serde(default)]
    pub station_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub url_resolved: Option<String>,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub countrycode: Option<String>,
    #[serde(default, deserialize_with = "opt_stringy_u32")]
    pub bitrate: Option<u32>,
    #[serde(default, deserialize_with = "opt_stringy_u32")]
    pub votes: Option<u32>,
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default, deserialize_with = "opt_string_or_array")]
    pub tags: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Country {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub iso_3166_1: Option<String>,
    #[serde(default)]
    pub stationcount: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Language {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub stationcount: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Tag {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub stationcount: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FavoritesResponse {
    #[serde(default)]
    pub favorites: HashMap<String, Favorite>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct User {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PresenceEntry {
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub guest: bool,
    #[serde(default)]
    pub station: Option<String>,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub active_seconds: u64,
    #[serde(default)]
    pub started_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminStats {
    #[serde(default)]
    pub stats_enabled: bool,
    #[serde(default)]
    pub guest_tracking_enabled: bool,
    #[serde(default)]
    pub active_users: Vec<PresenceEntry>,
    #[serde(default)]
    pub guests: Vec<PresenceEntry>,
}

/// Public runtime config from `/api/config`. Unknown fields are ignored so
/// older frontends keep working against newer backends and vice versa.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub allow_guest: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FavoritePayload {
    pub station_id: String,
    pub name: String,
    pub favicon: Option<String>,
    pub url: Option<String>,
    pub url_resolved: Option<String>,
    pub country: Option<String>,
    pub countrycode: Option<String>,
    pub bitrate: Option<u32>,
    pub votes: Option<u32>,
    pub genre: Option<String>,
    pub tags: Option<String>,
}

impl FavoritePayload {
    pub fn from_station(station: &Station, genre: Option<String>) -> Option<Self> {
        Self::from_station_with_fallback(station, None, genre)
    }

    pub fn from_station_with_fallback(
        station: &Station,
        fallback: Option<&Station>,
        genre: Option<String>,
    ) -> Option<Self> {
        let id = station_id(station).or_else(|| fallback.and_then(station_id))?;
        let stream = station
            .url_resolved
            .clone()
            .or_else(|| station.url.clone())
            .or_else(|| fallback.and_then(|saved| saved.url_resolved.clone()))
            .or_else(|| fallback.and_then(|saved| saved.url.clone()));
        Some(Self {
            station_id: id,
            name: if station.name.is_empty() {
                fallback.map(|saved| saved.name.clone()).unwrap_or_default()
            } else {
                station.name.clone()
            },
            favicon: station
                .favicon
                .clone()
                .or_else(|| fallback.and_then(|saved| saved.favicon.clone())),
            url: stream.clone(),
            url_resolved: stream,
            country: station
                .country
                .clone()
                .or_else(|| fallback.and_then(|saved| saved.country.clone())),
            countrycode: station
                .countrycode
                .clone()
                .or_else(|| fallback.and_then(|saved| saved.countrycode.clone())),
            bitrate: station
                .bitrate
                .or_else(|| fallback.and_then(|saved| saved.bitrate)),
            votes: station
                .votes
                .or_else(|| fallback.and_then(|saved| saved.votes)),
            genre,
            tags: station
                .tags
                .clone()
                .or_else(|| fallback.and_then(|saved| saved.tags.clone())),
        })
    }
}

/// Unified row for the Countries / Languages / Genres collection grids.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CollectionItem {
    pub label: String,
    pub filter_value: String,
    pub count: Option<u32>,
    pub icon_url: String,
}

pub fn station_id(station: &Station) -> Option<String> {
    station_id_ref(station).map(str::to_owned)
}

/// Borrowing form of [`station_id`] for comparison paths that scan large
/// station lists and must not allocate a `String` per element.
pub fn station_id_ref(station: &Station) -> Option<&str> {
    if !station.stationuuid.is_empty() {
        return Some(&station.stationuuid);
    }
    if let Some(uuid) = station.uuid.as_deref() {
        if !uuid.is_empty() {
            return Some(uuid);
        }
    }
    if let Some(id) = station.id.as_deref() {
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

pub fn station_stream_url(station: &Station) -> Option<String> {
    station
        .url_resolved
        .clone()
        .filter(|u| !u.is_empty())
        .or_else(|| station.url.clone().filter(|u| !u.is_empty()))
}

pub fn favorite_to_station(id: &str, fav: &Favorite) -> Station {
    Station {
        stationuuid: id.to_string(),
        name: fav.name.clone(),
        favicon: fav.favicon.clone(),
        country: fav.country.clone(),
        countrycode: fav.countrycode.clone(),
        bitrate: fav.bitrate,
        votes: fav.votes,
        genre: fav.genre.clone(),
        tags: fav.tags.clone(),
        url: fav.url.clone(),
        url_resolved: fav.url_resolved.clone(),
        ..Station::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{favorite_to_station, Favorite, FavoritePayload, Station};
    use crate::utils::station_flag_url;

    #[test]
    fn favorite_payload_preserves_station_country_code() {
        let station = Station {
            stationuuid: "station-id".to_string(),
            countrycode: Some("US".to_string()),
            ..Station::default()
        };
        let payload = FavoritePayload::from_station(&station, None).unwrap();

        assert_eq!(payload.countrycode.as_deref(), Some("US"));
    }

    #[test]
    fn favorite_payload_falls_back_to_saved_station_values() {
        let live = Station {
            stationuuid: "station-id".to_string(),
            ..Station::default()
        };
        let saved = Station {
            name: "Saved station".to_string(),
            country: Some("Canada".to_string()),
            countrycode: Some("CA".to_string()),
            url: Some("https://radio.example/stream".to_string()),
            ..Station::default()
        };
        let payload =
            FavoritePayload::from_station_with_fallback(&live, Some(&saved), None).unwrap();

        assert_eq!(payload.name, "Saved station");
        assert_eq!(payload.countrycode.as_deref(), Some("CA"));
        assert_eq!(
            payload.url_resolved.as_deref(),
            Some("https://radio.example/stream")
        );
    }

    #[test]
    fn favorite_station_preserves_its_country_flag_code() {
        let favorite = Favorite {
            countrycode: Some("US".to_string()),
            ..Favorite::default()
        };
        let station = favorite_to_station("station-id", &favorite);

        assert_eq!(station_flag_url(&station).as_deref(), Some("/flags/us.svg"));
    }
}
