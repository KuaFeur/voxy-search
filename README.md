# Voxy-search

Rust-based multi-source search service for Voxy. It queries configured publisher feeds concurrently, filters entries against a user query, deduplicates URLs and returns normalized results with source health information.

## Sources

| Publisher | Feed | Status |
|---|---|---|
| CNews | `https://www.cnews.fr/rss.xml` | Configured; runtime availability must be monitored |
| Numerama | `https://www.numerama.com/feed/` | Configured; runtime availability must be monitored |
| Frontières | `https://frontieresmedia.fr/feed/` | Unverified placeholder; the publisher's site returned Vercel challenge/429 responses during investigation |
| Frandroid | `https://www.frandroid.com/feed` | Configured; runtime availability must be monitored |
| Presse-citron | `https://www.presse-citron.net/feed/` | Configured; runtime availability must be monitored |

Frontières is deliberately isolated: its feed may fail without preventing the other four sources from returning results. Its configured URL is not a confirmed official feed. Replace it when an official editorial feed is verified. A web-search provider should be added separately for publishers without accessible RSS.

## API

- `GET /health` — service health.
- `GET /v1/search?q=android&limit=8` — searches configured feeds. Limit is clamped to 1–20.

A source failure is isolated and reported in the `sources` response field. The request fails only when every configured source is unavailable.

## Run locally

```sh
cargo run --release
curl "http://localhost:8080/v1/search?q=android"
```

## Docker

```sh
docker build -t voxy-search .
docker run --rm -p 8080:8080 voxy-search
```

Published image target: `ghcr.io/kuafeur/voxy-search:latest`

Environment variables:
- `BIND_ADDR` — bind address, default `0.0.0.0:8080`
- `RUST_LOG` — tracing filter, default `voxy_search=info,tower_http=info`

## Current scope

The initial implementation provides concurrent RSS retrieval and a JSON HTTP API. It does not yet include a third-party web search provider, article-page extraction, persistent caching, authentication, or an admin-managed source registry. These should be implemented behind provider interfaces.
