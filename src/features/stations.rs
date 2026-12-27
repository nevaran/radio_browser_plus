// Stations feature handlers
use crate::domain::Station;
use crate::error::Result;
use crate::infra::{RadioBrowserClient, StationOrder};
use axum::{extract::Query, Json};
use serde::Deserialize;
use tracing::debug;

#[derive(Clone)]
pub struct StationsHandlers {
    client: RadioBrowserClient,
    default_limit: u32,
}

/// Max length for free-text filters and ids.
const MAX_FILTER_LEN: usize = 200;
const MAX_STATION_ID_LEN: usize = 128;

/// Map the upstream `order`/`reverse` pair onto the supported orderings.
/// Anything outside the allowlist is rejected rather than forwarded: the
/// values end up in the upstream URL, and only `name` ascending plus the
/// descending popularity/bitrate orders are meaningful to callers.
fn parse_station_order(order: Option<&str>, reverse: Option<&str>) -> Result<StationOrder> {
    let reverse = match reverse.map(str::trim) {
        None | Some("") => false,
        Some(value) if value.eq_ignore_ascii_case("false") => false,
        Some(value) if value.eq_ignore_ascii_case("true") => true,
        Some(_) => {
            return Err(crate::error::AppError::BadRequest(
                "Invalid sort order".to_string(),
            ));
        }
    };
    let order = order.map(|value| value.trim().to_ascii_lowercase());
    let order = order.as_deref().filter(|value| !value.is_empty());
    let parsed = match (order, reverse) {
        (None, false) | (Some("name"), false) => StationOrder::Name,
        (Some("votes"), true) => StationOrder::VotesDesc,
        (Some("clickcount"), true) => StationOrder::ClickcountDesc,
        (Some("clicktrend"), true) => StationOrder::ClicktrendDesc,
        (Some("bitrate"), true) => StationOrder::BitrateDesc,
        _ => {
            return Err(crate::error::AppError::BadRequest(
                "Invalid sort order".to_string(),
            ));
        }
    };
    Ok(parsed)
}

fn check_filter_len(value: &str, what: &str) -> Result<()> {
    if value.chars().count() > MAX_FILTER_LEN {
        return Err(crate::error::AppError::BadRequest(format!(
            "{what} is too long"
        )));
    }
    Ok(())
}

/// Default station count per request, from `RADIO_BROWSER_STATION_LIMIT`
/// (0/unset/unparsable means 1000, -1 selects the upstream's 100000 limit).
/// Deliberately uncapped: an explicit positive operator setting is passed
/// through to the upstream API as-is.
/// Collection cards clamp their displayed counts to this: it is what a click
/// actually fetches, so larger upstream totals would be unreachable.
const DEFAULT_STATION_LIMIT: u32 = 1000;
const MAX_API_STATION_LIMIT: u32 = 100_000;

fn parse_station_limit(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.trim().parse::<i64>().ok())
        .and_then(|n| match n {
            -1 => Some(MAX_API_STATION_LIMIT),
            0 => Some(DEFAULT_STATION_LIMIT),
            n if n > 0 => u32::try_from(n).ok(),
            _ => None,
        })
        .unwrap_or(DEFAULT_STATION_LIMIT)
}

pub(crate) fn default_station_limit() -> u32 {
    parse_station_limit(std::env::var("RADIO_BROWSER_STATION_LIMIT").ok().as_deref())
}

impl StationsHandlers {
    pub fn new(client: RadioBrowserClient) -> Self {
        let default_limit = default_station_limit();
        tracing::info!(
            default_limit,
            "Station handlers initialized (RADIO_BROWSER_STATION_LIMIT)"
        );

        Self {
            client,
            default_limit,
        }
    }

    /// Resolve a client-supplied limit: missing/zero means the default,
    /// anything else is passed through to the upstream API uncapped.
    /// (Memory stays bounded by the per-response body cap; all station
    /// endpoints require authentication.)
    fn resolve_limit(&self, requested: Option<u32>) -> u32 {
        match requested {
            None | Some(0) => self.default_limit,
            Some(n) => n,
        }
    }

    /// GET /api/popular - Get popular stations
    pub async fn list_popular(
        &self,
        params: Query<PaginationParams>,
    ) -> Result<Json<Vec<Station>>> {
        debug!("Listing popular stations");
        let limit = self.resolve_limit(params.limit);
        let stations = self.client.get_popular_stations(limit).await?;
        Ok(Json(stations))
    }

    /// GET /api/search - Search stations
    pub async fn search(&self, Query(params): Query<SearchParams>) -> Result<Json<Vec<Station>>> {
        check_filter_len(&params.q, "Search query")?;
        let order = parse_station_order(params.order.as_deref(), params.reverse.as_deref())?;
        debug!("Searching stations with query: {}", params.q);
        let limit = self.resolve_limit(params.limit);
        let stations = self
            .client
            .search_stations(&params.q, limit, order)
            .await?;
        Ok(Json(stations))
    }

    /// GET /api/station/:id - Get station by ID
    pub async fn get_by_id(&self, station_id: String) -> Result<Json<Station>> {
        if station_id.len() > MAX_STATION_ID_LEN {
            return Err(crate::error::AppError::BadRequest(
                "Station id is too long".to_string(),
            ));
        }
        debug!("Getting station by id: {}", station_id);
        let station = self.client.get_station_by_id(&station_id).await?;
        Ok(Json(station))
    }

    /// Unified handler for all /api/stations filters
    pub async fn get_stations(
        &self,
        params: Query<StationsQueryParams>,
    ) -> Result<Json<Vec<Station>>> {
        let limit = self.resolve_limit(params.limit);
        let order = parse_station_order(params.order.as_deref(), params.reverse.as_deref())?;

        // Curated genre buckets (including Variety) take precedence over raw
        // tag queries when both are given. The genre fan-out merges per-tag
        // lists round-robin, so `order` has no effect there; callers sort
        // the merged set themselves.
        if let Some(genre) = &params.genre {
            check_filter_len(genre, "Genre filter")?;
            debug!("Getting stations by curated genre: {}", genre);
            return self
                .client
                .get_stations_by_genre(genre, limit)
                .await
                .map(Json);
        }

        if let Some(country) = &params.country {
            check_filter_len(country, "Country filter")?;
            debug!("Getting stations by country: {}", country);
            return self
                .client
                .get_stations_by_country(country, limit, order)
                .await
                .map(Json);
        }

        if let Some(language) = &params.language {
            check_filter_len(language, "Language filter")?;
            debug!("Getting stations by language: {}", language);
            return self
                .client
                .get_stations_by_language(language, limit, order)
                .await
                .map(Json);
        }

        if let Some(tag) = &params.tag {
            check_filter_len(tag, "Tag filter")?;
            debug!("Getting stations by tag: {}", tag);
            return self
                .client
                .get_stations_by_tag(tag, limit, order)
                .await
                .map(Json);
        }

        debug!("Listing all stations");
        self.client.get_all_stations(limit, order).await.map(Json)
    }
}

#[derive(Deserialize)]
pub struct StationsQueryParams {
    pub country: Option<String>,
    pub language: Option<String>,
    pub tag: Option<String>,
    pub genre: Option<String>,
    pub order: Option<String>,
    pub reverse: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Deserialize)]
pub struct PaginationParams {
    pub limit: Option<u32>,
}

#[derive(Deserialize)]
pub struct SearchParams {
    pub q: String,
    pub order: Option<String>,
    pub reverse: Option<String>,
    pub limit: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handlers_with_default(default_limit: u32) -> StationsHandlers {
        StationsHandlers {
            client: crate::infra::RadioBrowserClient::new(None),
            default_limit,
        }
    }

    #[test]
    fn limits_pass_through_uncapped() {
        let handlers = handlers_with_default(1000);
        assert_eq!(handlers.resolve_limit(None), 1000);
        assert_eq!(handlers.resolve_limit(Some(0)), 1000);
        assert_eq!(handlers.resolve_limit(Some(50)), 50);
        assert_eq!(handlers.resolve_limit(Some(10_000)), 10_000);
        assert_eq!(handlers.resolve_limit(Some(50_000)), 50_000);
        assert_eq!(handlers.resolve_limit(Some(u32::MAX)), u32::MAX);
    }

    #[test]
    fn station_limit_parses_cleanly() {
        assert_eq!(parse_station_limit(None), 1000);
        assert_eq!(parse_station_limit(Some("0")), 1000);
        assert_eq!(parse_station_limit(Some("-1")), 100_000);
        assert_eq!(parse_station_limit(Some("-2")), 1000);
        assert_eq!(parse_station_limit(Some(" 25 ")), 25);
        assert_eq!(parse_station_limit(Some("9999")), 9999);
        assert_eq!(parse_station_limit(Some("abc")), 1000);
    }

    #[test]
    fn station_order_parses_allowlisted_values() {
        assert_eq!(parse_station_order(None, None).unwrap(), StationOrder::Name);
        assert_eq!(
            parse_station_order(Some("name"), Some("false")).unwrap(),
            StationOrder::Name
        );
        assert_eq!(
            parse_station_order(Some("votes"), Some("true")).unwrap(),
            StationOrder::VotesDesc
        );
        assert_eq!(
            parse_station_order(Some("VOTES"), Some("TRUE")).unwrap(),
            StationOrder::VotesDesc
        );
        assert_eq!(
            parse_station_order(Some("clickcount"), Some("true")).unwrap(),
            StationOrder::ClickcountDesc
        );
        assert_eq!(
            parse_station_order(Some("clicktrend"), Some("true")).unwrap(),
            StationOrder::ClicktrendDesc
        );
        assert_eq!(
            parse_station_order(Some("bitrate"), Some("true")).unwrap(),
            StationOrder::BitrateDesc
        );
    }

    #[test]
    fn station_order_rejects_unlisted_values() {
        for (order, reverse) in [
            (Some("votes"), None),
            (Some("name"), Some("true")),
            (Some("bogus"), Some("true")),
            (Some("votes&limit=1"), Some("true")),
            (None, Some("true")),
            (Some("votes"), Some("maybe")),
        ] {
            assert!(
                parse_station_order(order, reverse).is_err(),
                "{order:?}/{reverse:?} must be rejected"
            );
        }
    }

    #[test]
    fn oversized_filters_are_rejected() {
        assert!(check_filter_len(&"x".repeat(200), "q").is_ok());
        assert!(check_filter_len(&"x".repeat(201), "q").is_err());
    }
}
