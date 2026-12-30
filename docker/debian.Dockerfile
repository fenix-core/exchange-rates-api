# Build stage
# The base image only provides rustup: rust-toolchain.toml sets the exact Rust
# version (same as CI), so the tag may trail it until Docker Hub publishes it.
# Debian release must match the
# runtime stage (glibc) — trixie.
FROM rust:1.100.1-slim-trixie AS builder

ARG BUILD_VERSION "0.0.1"
ARG BUILD_DATE "2026-04-01T00:00:00Z"

WORKDIR /app

# Install the pinned toolchain
COPY rust-toolchain.toml ./
RUN rustup toolchain install

# Copy Cargo.toml and Cargo.lock to cache dependencies.
# This is a key optimization: if these files do not change, Docker reuses this layer.
COPY Cargo.toml Cargo.lock ./

# Pre-compile dependencies into a cacheable layer.
# After compiling, remove only the placeholder app's artifacts so cargo
# recompiles ONLY our crate when real src/ arrives — deps stay cached.
RUN mkdir src/ && \
	echo "fn main() {println!(\"Hello\");}" > src/main.rs && \
	cargo build --release && \
	rm -rf src/main.rs \
		target/release/deps/exchange_rate_api* \
		target/release/deps/exchange-rate-api* \
		target/release/exchange-rate-api*


# Copy real source code and migrations.
# `migrations/` is required because `sqlx::migrate!` embeds the .sql files at compile time.
COPY src ./src
COPY migrations ./migrations

# Build your application in release mode
RUN cargo build --release --verbose



# Execution stage (smaller, safer final image)
FROM debian:trixie-slim

LABEL description="API RESTful for exchange rate queries"

# The argument should be duplicated at this stage
ARG BUILD_VERSION "0.0.1"
ARG BUILD_DATE "2026-04-01T00:00:00Z"

ENV \
	RUST_LOG="info" \
	PORT="8081" \
	# separated by commas "google.com, amazon.com, azure.com"
	ALLOWED_ORIGINS="*" \
	# Database: DB_URL takes priority; if empty the app composes the URL from the discrete parts below.
	# Defaults assume a local Postgres on the host network — override via docker-compose or `docker run -e`.
	DB_URL="" \
	DB_TYPE="postgres" \
	DB_HOST="localhost" \
	DB_PORT="5432" \
	DB_NAME="postgres" \
	DB_USER="postgres" \
	DB_PASSWORD="postgres" \
	# Docker-secrets path. If set + readable, takes priority over DB_PASSWORD. Empty by default.
	DB_PASSWORD_FILE="" \
	# Migrations role (DDL). If empty, app falls back to DB_USER (single-role mode for dev/tests).
	DB_MIGRATE_USER="" \
	DB_MIGRATE_PASSWORD="" \
	# Docker-secrets path. If set + readable, takes priority over DB_MIGRATE_PASSWORD.
	DB_MIGRATE_PASSWORD_FILE="" \
	# Apply pending migrations on `serve` startup. Run `./exchange-rate-api migrate` to apply on demand.
	DB_MIGRATE="Y" \
	# Cache: in-process by default. Set CACHE_IS_EXTERNAL=Y plus CACHE_URL or CACHE_HOST to attach Redis/Valkey/DragonflyDB/KeyDB.
	CACHE_IS_EXTERNAL="N" \
	CACHE_URL="" \
	CACHE_TYPE="redis" \
	CACHE_HOST="" \
	CACHE_PORT="6379" \
	CACHE_USER="" \
	CACHE_PASSWORD="" \
	# Docker-secrets path. If set + readable, takes priority over CACHE_PASSWORD.
	CACHE_PASSWORD_FILE="" \
	# Scheduler (spec 07). `SCHEDULER_ENABLED` accepts Y/YES/TRUE/T/1 (case-insensitive); anything else disables.
	# `SCHEDULER_RELOAD_INTERVAL_S` is read once at boot; non-positive values fall back to 300.
	SCHEDULER_ENABLED="Y" \
	SCHEDULER_RELOAD_INTERVAL_S="300" \
	# Per-provider fetch lock TTL (`lock:fetch:{providers_id}`), seconds.
	SCHEDULER_LOCK_TTL_S="300" \
	# Admin API (`/admin/*`) bearer token, >= 32 chars. Empty = admin routes off.
	ADMIN_API_TOKEN="" \
	# Where bulk-import uploads are spooled while the job runs.
	IMPORT_SPOOL_DIR="/tmp/exchange-rates-imports" \
	# Provider codes to register (comma-separated). Empty/all = every provider.
	PROVIDERS_ENABLED="" \
	# Provider circuit breaker: failures to open (0 = off) and cooldown.
	PROVIDER_CIRCUIT_THRESHOLD="5" \
	PROVIDER_CIRCUIT_COOLDOWN_S="60" \
	# Banxico SIE API token (free). Empty = MX/Banxico provider disabled.
	BANXICO_TOKEN="" \
	# Binance P2P reference trade size in VES (spec 15). Raise as VES devalues.
	BINANCE_P2P_TRANS_AMOUNT="10000" \
	# Notifications (ADR 0013): dispatcher on/off + webhook channel.
	NOTIFICATIONS_ENABLED="Y" \
	NOTIFICATIONS_POLL_INTERVAL_S="10" \
	# Master key (>= 32 chars) from which webhook secrets derive. Empty = webhooks off.
	WEBHOOK_SIGNING_KEY="" \
	WEBHOOK_TIMEOUT_S="10" \
	WEBHOOK_ALLOW_HTTP="N" \
	WEBHOOK_ALLOW_PRIVATE_TARGETS="N" \
	WEBHOOKS_MAX_PER_USER="5" \
	# Live event stream GET /v1/events (SSE).
	SSE_ENABLED="Y" \
	SSE_POLL_INTERVAL_S="2" \
	SSE_MAX_CONNECTIONS="1000" \
	SSE_MAX_CONNECTIONS_PER_IP="5" \
	SSE_REPLAY_HOURS="24" \
	# Max seconds to drain on SIGTERM; keep below the stop timeout (Docker: 10 s).
	SHUTDOWN_GRACE_PERIOD_S="8" \
	# auto | persistent (production: DB + cache must be up at startup) | stateless.
	APP_MODE="auto" \
	# all | api (HTTP only) | worker (scheduler + webhook dispatcher, /health only).
	APP_ROLE="all" \
	# Internal port for Prometheus GET /metrics. Empty = metrics off. Never publish it.
	METRICS_PORT="" \
	# Accounts + API keys (Fase 4). JWT_SECRET >= 32 bytes; empty = /auth, /me off.
	JWT_SECRET="" \
	JWT_ACCESS_TTL_S="900" \
	JWT_REFRESH_TTL_DAYS="30" \
	API_KEY_ENV="live" \
	API_KEYS_MAX_PER_USER="10" \
	# Per-IP limits (0 = off). Behind reverse proxies set TRUSTED_PROXY_HOPS.
	RATE_LIMIT_ANON_PER_MIN="0" \
	RATE_LIMIT_AUTH_PER_MIN="20" \
	# Failed sign-ins per account every 15 minutes (0 = off).
	RATE_LIMIT_LOGIN_PER_ACCOUNT="20" \
	TRUSTED_PROXY_HOPS="0" \
	VERSION=${BUILD_VERSION} \
	VERSION_DATE=${BUILD_DATE} \
	TZ="Europe/Berlin"

EXPOSE ${PORT}


# Install any OS dependencies your Rust binary might need
# For example, for applications that use OpenSSL:
RUN apt-get update && \
	apt-get install -y --no-install-recommends \
		libssl-dev \
		tzdata \
		ca-certificates && \
	echo "Set Timezone..." && \
	echo $TZ > /etc/timezone && \
	rm -rf /var/lib/apt/lists/*

WORKDIR /app


# Copy the compiled binary from the 'builder' stage
COPY --from=builder /app/target/release/exchange-rate-api .


# Add `fenix` as user
# (`adduser` / `addgroup` are not in the trixie-slim base image)
RUN groupadd fenix && \
	useradd --gid fenix \
		--no-create-home \
		--shell /bin/bash fenix && \
	chown -R fenix /app/ && \
	chmod +x /app

USER fenix


# Command to run the application when the container starts
CMD ["./exchange-rate-api"]
