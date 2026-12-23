# Voxy-search

Independent Rust search service for Voxy. It searches four publisher RSS/Atom feeds and uses a dedicated web-search provider for Frontières, whose website blocks direct automated requests.

## Sources

| Publisher | Retrieval method | Endpoint / domain |
|---|---|---|
| CNews | RSS | `https://www.cnews.fr/rss.xml` |
| Numerama | RSS | `https://www.numerama.com/feed/` |
| Frandroid | RSS | `https://www.frandroid.com/feed` |
| Presse-citron | RSS | `https://www.presse-citron.net/feed/` |
| Frontières | Web search | Brave Search, restricted to `frontieresmedia.fr` |

Frontières is not configured with a guessed RSS URL. Its official `.fr` website returned automated-access protection (Vercel challenge / HTTP 429) during investigation. The service therefore asks Brave Search for pages matching `site:frontieresmedia.fr` and rejects every result whose URL is not HTTPS on that exact publisher domain. A search result surfaced on `frontieresmedia.net`, but that domain has not been verified as an official Frontières property and is intentionally not trusted or queried.

The four RSS URLs are configured endpoints, not a guarantee of uptime. Each provider is isolated: one unavailable source does not prevent the others from returning results.

## Features

- Rust async HTTP service (Axum + Tokio).
- Four RSS/Atom sources queried concurrently.
- Frontières web search through Brave Search API.
- Strict publisher-domain validation for Frontières results.
- RSS response streaming with a 4 MiB limit; article extraction capped at 3 MiB.
- URL normalization and deduplication.
- Keyword relevance scoring and publication-date tie-breaking.
- In-memory LRU/TTL-style cache (Moka), 5-minute TTL, maximum 512 entries.
- Per-provider status and error reporting.
- Article text extraction for the five publisher domains.
- Optional API-key authentication.
- Structured JSON logs, request timeout and graceful shutdown.
- Non-root, read-only Docker deployment profile.

## API

### Health

`GET /health`

### Search

`GET /v1/search?q=android&limit=8`

When `API_KEY` is configured, send `X-API-Key: <secret>`.

Example:

```sh
curl -H "X-API-Key: $API_KEY" "http://localhost:8080/v1/search?q=android&limit=8"
```

The JSON response includes `query`, `total`, `results`, `sources` and `generated_at`. Each source reports `ok` or `unavailable`, its result count and an optional error.

### Article extraction

`GET /v1/article?url=https%3A%2F%2Fwww.numerama.com%2F...`

Only HTTPS URLs hosted on the allowlisted publisher domains are accepted. Redirects are disabled, responses must be HTML and the body is capped at 3 MiB. This endpoint returns title, description and extracted article paragraphs.

## Configuration

Copy `.env.example` to `.env` and set:

| Variable | Required | Purpose |
|---|---|---|
| `API_KEY` | Production | Protects search and article endpoints |
| `BRAVE_SEARCH_API_KEY` | Yes for Frontières | Brave Search API credential |
| `BIND_ADDR` | No | Default `0.0.0.0:8080` |
| `RUST_LOG` | No | Default `voxy_search=info,tower_http=info` |

Without `BRAVE_SEARCH_API_KEY`, the other four RSS sources continue to work and Frontières is reported as unavailable. Obtain a key from the Brave Search API dashboard; do not commit it to Git.

## Run locally

```sh
cp .env.example .env
# Edit .env and provide API_KEY and BRAVE_SEARCH_API_KEY
cargo run --release
```

## Docker Compose

```sh
cp .env.example .env
# Edit .env
docker compose up -d
docker compose logs -f voxy-search
```

The Compose profile binds the service to localhost only, drops Linux capabilities, uses a read-only root filesystem, disables privilege escalation and applies CPU/memory/PID limits. Put it behind a trusted reverse proxy if Voxy accesses it remotely.

## Docker image

`ghcr.io/kuafeur/voxy-search:latest`

The GitHub Actions workflow runs tests, formatting and Clippy before publishing multi-architecture images for `linux/amd64` and `linux/arm64`.

## Current limitations

- Search relevance is lexical rather than semantic.
- The cache is in-memory and is cleared on restart.
- Brave Search API usage and quotas depend on the configured Brave plan.
- The publisher feeds can change or become unavailable; provider failures are exposed in the response.
- Article extraction is best-effort and does not bypass paywalls, bot protections or publisher access controls.
