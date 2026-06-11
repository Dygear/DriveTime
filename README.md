# DriveTime

A small traffic-aware drive-time planner. Give it your home and work address and
it shows the predicted driving time in **both** directions at every 15-minute
step from 06:00 to 18:00 — so you can pick the best time to head into the office
and the best time to head home.

Drive times come from **Google's Routes API**, which models predicted traffic
for a given future departure time. The app shows both the traffic-aware time and
the free-flow (no-traffic) time, so you can see how much rush hour actually costs
you. The table also highlights the current 15-minute slot when you're viewing
today, and updates that highlight every minute.

- **Backend:** Rust (axum + reqwest + tokio)
- **Frontend:** a single HTML5 page (Chart.js for the graphs)
- The routing layer lives behind a small abstraction (`src/provider.rs`), so
  another provider — Apple Maps Server API, TomTom, HERE — can be slotted in
  later without touching the handlers.

## Quick start

```sh
git clone <your-repo-url> drivetime
cd drivetime

cp .env.example .env        # then edit .env and paste in your API key
cargo run
```

Open <http://127.0.0.1:8080>, enter your two addresses, pick a date, and hit
**Compute**. Your addresses are remembered in the browser.

## Configuration: the `.env` file

On startup the app loads a `.env` file from the project root (the folder with
`Cargo.toml`) if one is present, then reads its settings from the environment.
A template is provided in [`.env.example`](.env.example) — copy it and fill in
your key:

```sh
cp .env.example .env
```

Then open `.env` and set the values:

```dotenv
# Required: a Google Cloud API key with the Routes API enabled.
GOOGLE_MAPS_API_KEY=AIzaSyD-your-real-key-here

# Optional: the port to listen on (defaults to 8080).
PORT=8080
```

Notes:

- **`.env` is git-ignored** (see [`.gitignore`](.gitignore)) so your key is
  never committed. Only `.env.example` — which has no real key — is checked in.
- Real environment variables take precedence over `.env`. So you can also skip
  the file entirely and export the key in your shell instead:
  ```sh
  export GOOGLE_MAPS_API_KEY="AIzaSyD-your-real-key-here"
  cargo run
  ```
- **Restart the server after changing `.env`** — it's only read at startup.
- Never paste your key into source files, issues, or commits. If a key is ever
  exposed, delete it in the Cloud Console and create a new one.

## Getting a Google Maps API key

You need a Google Cloud project with the **Routes API** enabled and an API key.
Google's Maps Platform includes a recurring monthly free credit that comfortably
covers personal use, but a billing account must be attached to the project.

1. **Create or select a project** in the
   [Google Cloud Console](https://console.cloud.google.com/projectcreate).
2. **Enable billing** for the project (required even within the free tier):
   [Billing](https://console.cloud.google.com/billing).
3. **Enable the Routes API** — this specific API, not the older Directions API:
   [Enable Routes API](https://console.cloud.google.com/apis/library/routes.googleapis.com).
4. **Create an API key** under
   [APIs & Services → Credentials](https://console.cloud.google.com/apis/credentials)
   → *Create credentials* → *API key*. Copy the key into your `.env`.
5. **(Recommended) Restrict the key** so it can only call what you need: in the
   key's settings, under *API restrictions*, limit it to the **Routes API**.

Reference docs:

- Routes API overview: <https://developers.google.com/maps/documentation/routes>
- Get an API key: <https://developers.google.com/maps/documentation/routes/get-api-key>
- Using API keys: <https://developers.google.com/maps/documentation/routes/auth>

### If lookups fail

The app surfaces Google's error message in a red panel at the top of the page.
The most common causes are:

- `API key not valid` / `PERMISSION_DENIED` — the key is wrong, restricted too
  tightly, or pasted with extra whitespace.
- `Routes API has not been used in project … or it is disabled` — enable the
  Routes API (step 3 above).
- Billing not enabled on the project (step 2).

Fix the key in `.env`, then restart the server.

## How it works

Each "Compute" builds the 06:00–18:00 grid (49 slots) and, for every slot, asks
the Routes API for `home → work` and `work → home` — about 98 lookups, run with
a small concurrency cap. For each leg you get:

- **With traffic** — `duration` (predictive traffic at that departure time)
- **No traffic** — `staticDuration` (free-flow)

The best (fastest) departure time per direction is highlighted in the summary
cards and the table.

### A note on past times

The Routes API only predicts traffic for departure times **in the future**. If
you choose today and part of the 06:00–18:00 window has already passed, those
earlier slots fall back to free-flow times only (and are dimmed in the table).
For planning a normal day, pick **tomorrow** (or any future weekday) so every
slot gets a real traffic prediction.

## Project layout

```
Cargo.toml
.env.example     copy to .env and add your key (.env is git-ignored)
src/
  main.rs        server, time-grid logic, the /api/drivetimes endpoint
  provider.rs    Google Routes API client + provider abstraction
static/
  index.html     the whole UI
```

## API

`POST /api/drivetimes`

```json
{ "home": "123 Main St, ...", "work": "456 Office Park Dr, ...", "date": "2026-06-12" }
```

Returns a `slots` array; each slot has a `time` label, a `past` flag, and
`to_work` / `to_home` legs with `duration_secs`, `static_secs`,
`distance_meters`, and an optional `error`.
