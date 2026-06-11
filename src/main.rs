//! DriveTime — a small traffic-aware drive-time planner.
//!
//! Serves a single-page UI and one JSON endpoint that, given a home and work
//! address, returns the predicted driving time in both directions at every
//! 15-minute step from 06:00 to 18:00 on a chosen date. The numbers come from
//! Google's Routes API, which models (predicted) traffic for future departure
//! times — so this is more than a straight point-to-point distance estimate.

mod provider;

use std::net::SocketAddr;

use axum::{
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use chrono::{Datelike, DateTime, Local, NaiveDate, TimeZone, Utc};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};

use provider::{GoogleRoutes, RouteOutcome};

/// How many Routes API calls to keep in flight at once. A full request fans
/// out to 49 slots x 2 directions = 98 lookups; this keeps that civil.
const MAX_CONCURRENCY: usize = 8;

const START_HOUR: u32 = 6;
const END_HOUR: u32 = 18;
const STEP_MINUTES: u32 = 15;

#[derive(Clone)]
struct AppState {
    provider: GoogleRoutes,
}

#[tokio::main]
async fn main() {
    // Load variables from a local .env file if present (real env vars win).
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("drivetime=info")),
        )
        .init();

    let api_key = std::env::var("GOOGLE_MAPS_API_KEY").unwrap_or_default();
    if api_key.trim().is_empty() {
        tracing::warn!(
            "GOOGLE_MAPS_API_KEY is not set — the UI will load but lookups will fail. \
             Set it before running, e.g. `export GOOGLE_MAPS_API_KEY=...`"
        );
    }

    let state = AppState {
        provider: GoogleRoutes::new(api_key),
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/api/health", get(health))
        .route("/api/drivetimes", post(drivetimes))
        .with_state(state);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| panic!("could not bind {addr}: {e}"));
    tracing::info!("DriveTime listening on http://{addr}");

    axum::serve(listener, app).await.expect("server error");
}

async fn index() -> impl IntoResponse {
    Html(include_str!("../static/index.html"))
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

#[derive(Deserialize)]
struct DriveRequest {
    home: String,
    work: String,
    /// Local date as `YYYY-MM-DD`. Defaults to today if omitted/blank.
    #[serde(default)]
    date: String,
}

#[derive(Serialize)]
struct Leg {
    duration_secs: Option<u64>,
    static_secs: Option<u64>,
    distance_meters: Option<u64>,
    error: Option<String>,
}

impl From<Result<RouteOutcome, String>> for Leg {
    fn from(r: Result<RouteOutcome, String>) -> Self {
        match r {
            Ok(o) => Leg {
                duration_secs: Some(o.duration_secs),
                static_secs: o.static_secs,
                distance_meters: o.distance_meters,
                error: None,
            },
            Err(e) => Leg {
                duration_secs: None,
                static_secs: None,
                distance_meters: None,
                error: Some(e),
            },
        }
    }
}

#[derive(Serialize)]
struct Slot {
    /// `HH:MM` local label.
    time: String,
    /// True when this departure time is already in the past (no traffic model).
    past: bool,
    to_work: Leg,
    to_home: Leg,
}

#[derive(Serialize)]
struct DriveResponse {
    date: String,
    home: String,
    work: String,
    timezone: String,
    slots: Vec<Slot>,
}

/// One unit of work handed to the concurrency pool.
struct Job {
    slot_index: usize,
    /// false = to_work (home->work), true = to_home (work->home)
    to_home: bool,
    origin: String,
    destination: String,
    departure: Option<DateTime<Utc>>,
}

async fn drivetimes(
    State(state): State<AppState>,
    Json(req): Json<DriveRequest>,
) -> Result<Json<DriveResponse>, (StatusCode, Json<serde_json::Value>)> {
    let home = req.home.trim().to_string();
    let work = req.work.trim().to_string();
    if home.is_empty() || work.is_empty() {
        return Err(bad_request("Both a home and a work address are required."));
    }

    let date = parse_date(&req.date)
        .ok_or_else(|| bad_request("Date must be in YYYY-MM-DD format."))?;

    let now = Utc::now();

    // Build the 06:00..=18:00 grid of local departure times.
    let mut labels: Vec<String> = Vec::new();
    let mut departures: Vec<Option<DateTime<Utc>>> = Vec::new();
    let mut past_flags: Vec<bool> = Vec::new();

    let mut minutes = START_HOUR * 60;
    let end = END_HOUR * 60;
    while minutes <= end {
        let hh = minutes / 60;
        let mm = minutes % 60;
        labels.push(format!("{hh:02}:{mm:02}"));

        match local_to_utc(date, hh, mm) {
            Some(dt_utc) => {
                let is_past = dt_utc <= now;
                past_flags.push(is_past);
                // Only send a departure time when it is in the future; Google
                // rejects past departure times for traffic-aware routing.
                departures.push(if is_past { None } else { Some(dt_utc) });
            }
            None => {
                // Nonexistent local time (DST spring-forward gap, etc.).
                past_flags.push(false);
                departures.push(None);
            }
        }
        minutes += STEP_MINUTES;
    }

    // Fan out: two directions per slot.
    let mut jobs: Vec<Job> = Vec::with_capacity(labels.len() * 2);
    for (i, dep) in departures.iter().enumerate() {
        jobs.push(Job {
            slot_index: i,
            to_home: false,
            origin: home.clone(),
            destination: work.clone(),
            departure: *dep,
        });
        jobs.push(Job {
            slot_index: i,
            to_home: true,
            origin: work.clone(),
            destination: home.clone(),
            departure: *dep,
        });
    }

    let provider = state.provider.clone();
    let results: Vec<(usize, bool, Leg)> = stream::iter(jobs)
        .map(|job| {
            let provider = provider.clone();
            async move {
                let leg: Leg = provider
                    .route(&job.origin, &job.destination, job.departure)
                    .await
                    .into();
                (job.slot_index, job.to_home, leg)
            }
        })
        .buffer_unordered(MAX_CONCURRENCY)
        .collect()
        .await;

    // Reassemble into ordered slots.
    let mut slots: Vec<Slot> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| Slot {
            time: label.clone(),
            past: past_flags[i],
            to_work: empty_leg(),
            to_home: empty_leg(),
        })
        .collect();

    for (idx, to_home, leg) in results {
        if to_home {
            slots[idx].to_home = leg;
        } else {
            slots[idx].to_work = leg;
        }
    }

    Ok(Json(DriveResponse {
        date: format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
        home,
        work,
        timezone: Local::now().offset().to_string(),
        slots,
    }))
}

fn empty_leg() -> Leg {
    Leg {
        duration_secs: None,
        static_secs: None,
        distance_meters: None,
        error: None,
    }
}

/// Parse `YYYY-MM-DD`, defaulting to the local "today" when blank.
fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    if s.is_empty() {
        return Some(Local::now().date_naive());
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// Build a UTC instant from a local calendar date + wall-clock time.
fn local_to_utc(date: NaiveDate, hour: u32, minute: u32) -> Option<DateTime<Utc>> {
    let naive = date.and_hms_opt(hour, minute, 0)?;
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => Some(dt.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(dt, _) => Some(dt.with_timezone(&Utc)),
        chrono::LocalResult::None => None,
    }
}

fn bad_request(msg: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": msg })),
    )
}
