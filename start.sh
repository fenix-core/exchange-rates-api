#!/bin/bash

# show errors and exit on error
set -euo pipefail;

# ./start.sh        API without persistence (or with whatever `.env` configures)
# ./start.sh --db   API + local dev Postgres in Docker: accounts, admin, history

cd "$(dirname "${BASH_SOURCE[0]}")";


DB_CONTAINER="exchange-rates-dev-postgres";
DB_PORT="55433";

start_database() {
  if docker container inspect "$DB_CONTAINER" > /dev/null 2>&1; then
    docker start "$DB_CONTAINER" > /dev/null;
  else
    docker run -d --name "$DB_CONTAINER" \
      -e POSTGRES_PASSWORD=postgres \
      -p "127.0.0.1:${DB_PORT}:5432" \
      postgres:19-alpine > /dev/null;
  fi

  # Over TCP: during the first init the server only listens on its socket.
  echo "Waiting for ${DB_CONTAINER} on port ${DB_PORT}...";
  local attempt;
  for attempt in {1..60}; do
    if docker exec "$DB_CONTAINER" pg_isready -q -h 127.0.0.1 -U postgres; then
      # Idempotent: roles required by the migrations + search_path.
      docker exec -i "$DB_CONTAINER" psql -q -v ON_ERROR_STOP=1 -U postgres < .github/ci/test-db-roles.sql;
      return 0;
    fi
    sleep 1;
  done

  echo "ERROR: ${DB_CONTAINER} is not ready, see: docker logs ${DB_CONTAINER}" >&2;
  return 1;
}


case "${1:-}" in
  "")
    ;;
  --db)
    start_database;
    # The local database always wins over `.env`, so migrations never reach another one.
    export DB_URL="postgres://postgres:postgres@127.0.0.1:${DB_PORT}/postgres";
    export DB_MIGRATE_URL="$DB_URL";
    # Dev-only secrets, override them from your shell.
    export JWT_SECRET="${JWT_SECRET:-local-dev-jwt-secret-not-for-production}";
    export ADMIN_API_TOKEN="${ADMIN_API_TOKEN:-local-dev-admin-token-not-for-production}";
    ;;
  *)
    echo "Usage: ./start.sh [--db]" >&2;
    exit 1;
    ;;
esac


cargo run;
