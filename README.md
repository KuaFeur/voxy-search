# Voxy-search

Voxy-search is a standalone Rust HTTP service used by Voxy to search and retrieve articles from five French publishers.

## Publishers and retrieval

| Publisher | Retrieval | Feed |
|---|---|---|
| CNews | Direct RSS | https://www.cnews.fr/rss.xml |
| Numerama | Direct RSS | https://www.numerama.com/feed/ |
| Frandroid | Direct RSS | https://www.frandroid.com/feed |
| Presse-citron | Direct RSS | https://www.presse-citron.net/feed/ |
| Frontières | Google Actualités RSS | https://news.google.com/rss/search?q=site%3Afrontieresmedia.fr |

Frontières' official website applies automated-access protection, so the service does not scrape its homepage or guess a publisher RSS endpoint. It queries Google Actualités' public RSS search endpoint with site:frontieresmedia.fr and the user's search terms. Google News article links are followed only through HTTPS Google-owned hosts and then only to frontieresmedia.fr or www.frontieresmedia.fr. Results that do not resolve to the official domain are discarded.

Google News RSS is a public, undocumented feed interface rather than a contractual API. It does not require an API key, but Google may change its format, throttle requests or return no indexed results. The source status in every search response exposes this condition. The four direct publisher feeds are independent: a failed provider does not block the others.

The configured direct feed URLs are identified in the publisher feed documentation and current RSS directory listings checked on 23 December 2026. Runtime availability remains provider-controlled and is monitored per request.

## Architecture

- Runtime: Rust 2024, Tokio, Axum and Reqwest with Rustls.
- Feed parsing: feed-rs handles RSS and Atom.
- Concurrency: four direct RSS providers in parallel; Frontières link resolution is bounded to five concurrent redirects; total search concurrency is capped at 32.
- Cache: Moka in-memory cache, 5-minute TTL and maximum capacity of 512 search keys.
- Ranking: lexical term-match score, then publication timestamp. Entries without a valid publication date sort last.
- Deduplication: URL fragments and common tracking parameters are removed; content-bearing query parameters are retained.
- Content extraction: scraper extracts article text from the five allowlisted publisher domains.
- Resilience: per-provider failure isolation, bounded response bodies, network timeouts, one retry for transient feed errors, structured JSON logs and graceful SIGTERM/SIGINT shutdown.
- Security: mandatory API key (minimum 32 characters), constant-time key comparison, exact HTTPS host allowlists, restricted redirect policy, no user-controlled arbitrary fetch destination, request timeouts and non-root Docker image.

## API

All endpoints are served on port 8080. /health is public. Search and article endpoints require the X-API-Key header.

### Health

GET /health

Example response:

~~~json
{
  "status": "ok",
  "service": "voxy-search",
  "version": "0.3.0"
}
~~~

### Search

GET /v1/search?q=android&limit=8

- q: required UTF-8 search query, 1–300 bytes after trimming.
- limit: optional result cap; defaults to 8 and is clamped to 1–20.
- Header: X-API-Key: <API_KEY>.

Example:

~~~sh
curl -fsS \\
  -H "X-API-Key: $API_KEY" \\
  "http://127.0.0.1:8080/v1/search?q=android&limit=8"
~~~

The JSON response includes query, total, results, sources and generated_at. Each result includes title, URL, summary, publisher, publication timestamp and lexical score. Each source reports ok or unavailable, its result count and an optional diagnostic error.

A source can report ok with count 0 when the feed is reachable but has no matching articles. The service returns HTTP 503 only when every source fails.

### Article extraction

GET /v1/article?url=<percent-encoded-article-url>

Example:

~~~sh
curl -fsS \\
  -H "X-API-Key: $API_KEY" \\
  --get --data-urlencode "url=https://www.numerama.com/..." \\
  "http://127.0.0.1:8080/v1/article"
~~~

Only HTTPS URLs on the five exact publisher host allowlists are accepted. Redirects are disabled for article extraction. Responses must be HTML and are streamed with a 3 MiB cap. The returned object contains url, title, description and content (plain text, capped at 20,000 characters). Extraction is best-effort: paywalls, anti-bot pages and publisher layout changes may prevent extraction.

## Configuration

| Variable | Required | Default | Description |
|---|---:|---|---|
| API_KEY | Yes | — | Random secret, at least 32 characters; protects search and article endpoints. |
| BIND_ADDR | No | 0.0.0.0:8080 | HTTP listen address. |
| RUST_LOG | No | voxy_search=info,tower_http=info | tracing filter. |

Create a secret:

~~~sh
openssl rand -hex 32
~~~

Never commit a real .env file or API secret. The service refuses to start if API_KEY is missing, too short or still set to the example placeholder. dotenvy loads .env for direct local runs; Docker Compose injects the variables through env_file.

## Local development

Prerequisites: Rust 1.85 or newer (stable toolchain recommended).

~~~sh
cp .env.example .env
# Replace API_KEY with the output of: openssl rand -hex 32
cargo fmt --all -- --check
cargo test --all-targets
cargo clippy --all-targets
cargo run --release
~~~

Health check:

~~~sh
curl -fsS http://127.0.0.1:8080/health
~~~

## Docker deployment

Published image: ghcr.io/kuafeur/voxy-search:latest

Multi-platform targets: linux/amd64 and linux/arm64.

~~~sh
cp .env.example .env
# Edit .env and set API_KEY to a generated 64-character hexadecimal secret.
docker compose pull
docker compose up -d
docker compose logs -f voxy-search
~~~

Compose binds the service to 127.0.0.1:8080 on the host. Expose it only through a trusted reverse proxy or private network. The container runs as non-root, has a read-only root filesystem, drops Linux capabilities, disables privilege escalation, and has CPU, memory and PID limits. It handles SIGTERM for clean container shutdown.

### Production smoke tests

~~~sh
# Public health endpoint
curl -fsS http://127.0.0.1:8080/health

# Missing or invalid API key must be rejected (HTTP 401)
curl -sS -o /dev/null -w "%{http_code}\\n" \\
  "http://127.0.0.1:8080/v1/search?q=android"

# Authenticated search
curl -fsS -H "X-API-Key: $API_KEY" \\
  "http://127.0.0.1:8080/v1/search?q=android&limit=5"
~~~

## CI and release process

GitHub Actions runs on pushes to main, tags matching v*, pull requests and manual dispatch:

1. cargo test --all-targets
2. cargo fmt --all and a formatting check
3. cargo clippy --all-targets
4. Multi-platform Docker build and push to GHCR (non-PR events only).

Docker publication is gated behind successful Rust tests. latest is published from main; tags and commit SHA tags are also published. The workflow cancels superseded pushes to the same ref.

## Operational notes and failure modes

- A provider marked unavailable is isolated; successful providers still contribute results.
- HTTP 503 means all five source fetches failed. Check outbound DNS/HTTPS, provider status pages and container logs.
- Frontières may return zero results if Google News has not indexed the matching article or changes the RSS/redirect behaviour.
- The article endpoint can fail for anti-bot responses, paywalls, non-HTML pages, redirects or publisher markup changes.
- Search results are not a semantic search ranking. Matching is lexical and publication date breaks score ties.
- Cache contents are in memory and disappear on restart.
- Do not expose port 8080 directly to the public Internet. Use TLS and a firewall/reverse proxy, and rotate API_KEY if it is disclosed.
- Google Actualités RSS is intentionally used without an API key. No Brave Search credential or third-party search API subscription is required.
