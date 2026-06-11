//! Routing provider abstraction.
//!
//! Only Google's Routes API is implemented today, but everything the rest of
//! the app touches goes through `RouteOutcome` / the `route()` method, so a
//! second provider (Apple Maps Server API, TomTom, HERE...) can be slotted in
//! later without changing the handlers.

use chrono::{DateTime, Utc};
use serde::Deserialize;

/// Result of a single origin->destination lookup at one departure time.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RouteOutcome {
    /// Travel time accounting for (predicted) traffic, in seconds.
    pub duration_secs: u64,
    /// Travel time with no traffic model ("free-flow"), in seconds, if known.
    pub static_secs: Option<u64>,
    /// Route distance in meters, if known.
    pub distance_meters: Option<u64>,
}

/// Google Routes API client (`directions/v2:computeRoutes`).
#[derive(Clone)]
pub struct GoogleRoutes {
    http: reqwest::Client,
    api_key: String,
}

const ENDPOINT: &str = "https://routes.googleapis.com/directions/v2:computeRoutes";

impl GoogleRoutes {
    pub fn new(api_key: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("failed to build HTTP client");
        Self { http, api_key }
    }

    /// Look up the drive time from `origin` to `destination`.
    ///
    /// When `departure` is `Some` and in the future, Google returns a
    /// traffic-aware (predictive) duration. When `None`, the duration is
    /// free-flow with no traffic model.
    pub async fn route(
        &self,
        origin: &str,
        destination: &str,
        departure: Option<DateTime<Utc>>,
    ) -> Result<RouteOutcome, String> {
        let mut body = serde_json::json!({
            "origin": { "address": origin },
            "destination": { "address": destination },
            "travelMode": "DRIVE",
            "routingPreference": "TRAFFIC_AWARE",
            "computeAlternativeRoutes": false,
            "units": "IMPERIAL",
        });

        if let Some(dt) = departure {
            // RFC3339 / ISO-8601 in UTC, e.g. 2026-06-12T13:00:00Z
            body["departureTime"] = serde_json::Value::String(
                dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            );
        } else {
            // No traffic model without a future departure time.
            body["routingPreference"] =
                serde_json::Value::String("TRAFFIC_UNAWARE".into());
        }

        let resp = self
            .http
            .post(ENDPOINT)
            .header("Content-Type", "application/json")
            .header("X-Goog-Api-Key", &self.api_key)
            .header(
                "X-Goog-FieldMask",
                "routes.duration,routes.staticDuration,routes.distanceMeters",
            )
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("failed to read response body: {e}"))?;

        if !status.is_success() {
            // Google returns errors as {"error":{"code":..,"message":..,"status":..}}.
            // Pull the human-readable message when present; fall back to the body.
            let detail = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| truncate(&text, 400));
            return Err(format!("Routes API {status}: {detail}"));
        }

        let parsed: RoutesResponse = serde_json::from_str(&text)
            .map_err(|e| format!("could not parse Routes API response: {e}"))?;

        let route = parsed
            .routes
            .into_iter()
            .next()
            .ok_or_else(|| "no route found between these addresses".to_string())?;

        let duration_secs = parse_duration(route.duration.as_deref())
            .ok_or_else(|| "Routes API returned no duration".to_string())?;

        Ok(RouteOutcome {
            duration_secs,
            static_secs: parse_duration(route.static_duration.as_deref()),
            distance_meters: route.distance_meters,
        })
    }
}

#[derive(Deserialize)]
struct RoutesResponse {
    #[serde(default)]
    routes: Vec<RouteEntry>,
}

#[derive(Deserialize)]
struct RouteEntry {
    duration: Option<String>,
    #[serde(rename = "staticDuration")]
    static_duration: Option<String>,
    #[serde(rename = "distanceMeters")]
    distance_meters: Option<u64>,
}

/// Google encodes durations as protobuf-style strings like "1234s".
fn parse_duration(s: Option<&str>) -> Option<u64> {
    let s = s?.trim();
    let digits = s.strip_suffix('s').unwrap_or(s);
    // Durations are whole seconds here; tolerate a stray fractional part.
    digits.split('.').next()?.parse::<u64>().ok()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…")
    }
}
