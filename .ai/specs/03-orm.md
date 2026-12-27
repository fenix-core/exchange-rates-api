# Spec 03 — ORM (sqlx)

> **Estado (2026-12-27):** el código no usa las macros `query!` ni `.sqlx/`, sino `sqlx::query_as` con `.bind()`, verificado por los tests `#[sqlx::test]`. Lo que sigue sobre verificación al compilar y builds offline es diseño no adoptado. Los repositorios reales están en `src/repository/`.

> **Convención obligatoria:** ver [ADR 0006](../decisions/0006-table-convention.md). Este spec asume que toda tabla tiene `{tabla}_id BIGINT PK + uuid + is_active + status + timestamps`.

## Por qué sqlx (no diesel)

- Async nativo (encaja con Tokio + Axum).
- Queries verificadas en compile-time con `query!`/`query_as!` (requiere `DATABASE_URL` o `cargo sqlx prepare` para offline builds).
- Migraciones simples con CLI propio.
- Sin DSL — escribes SQL real, fácil de debuguear.

## Dependencias (`Cargo.toml`)

```toml
sqlx = { version = "0.8", features = [
  "runtime-tokio-rustls",
  "postgres",
  "macros",
  "migrate",
  "chrono",
  "uuid",
  "json",
  "rust_decimal",
] }
rust_decimal = { version = "1", features = ["serde-with-str"] }
```

## Pool

```rust
let pool = PgPoolOptions::new()
    .max_connections(cfg.db_max_connections)
    .acquire_timeout(Duration::from_secs(5))
    .connect(&cfg.database_url).await?;
```

`PgPool` se inserta en `AppState` y se clona libremente (es `Arc` interno).

## Migrations

### Estructura

```
migrations/
├── 20260101000001_initial.sql            # tablas catálogo + rates
├── 20260101000002_auth.sql               # users, plans, subscriptions, api_keys
├── 20260101000003_developer_license.sql
├── 20260101000004_plugins.sql
├── 20260101000005_webhooks.sql
└── 20260101000006_bulk_imports.sql
```

### Comandos

```bash
cargo install sqlx-cli --no-default-features --features rustls,postgres
sqlx migrate add nombre_descriptivo
sqlx migrate run                # aplicar pendientes
sqlx migrate revert             # rollback de la última
sqlx migrate info               # estado
```

### Auto-run en bootstrap

```rust
sqlx::migrate!("./migrations").run(&pool).await?;
```

## Queries: `query!` vs `query_as!`

### `query!` para INSERT/UPDATE/DELETE

```rust
sqlx::query!(
    r#"INSERT INTO rates (
         providers_id, currencies_id, base_currencies_id, rate, inverted_rate,
         trade_side, published_at, valid_from, valid_until, source_hash, raw
       )
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
       ON CONFLICT (providers_id, currencies_id, published_at, trade_side) DO NOTHING"#,
    providers_id,           // i64
    currencies_id,          // i64
    base_currencies_id,     // i64
    rate,                   // rust_decimal::Decimal
    inverted_rate,
    trade_side as RatesTradeSide,  // 'mid' en fuentes de lado único (bancos centrales)
    published_at,
    valid_from,
    valid_until,
    source_hash,
    serde_json::to_value(&raw)?,
)
.execute(pool)
.await?;
```

Nota: `is_active`, `status`, `created_at`, `updated_at` y `uuid` se omiten en INSERT — los defaults de la tabla los completan.

El target del `ON CONFLICT` **debe coincidir exactamente con la constraint** `UNIQUE (providers_id, currencies_id, published_at, trade_side)`; omitir `trade_side` hace fallar la query en runtime. Ver [spec 02](02-database.md#4-rates) y [spec 15](15-provider-binance-p2p.md).

### `query_as!` para SELECT con struct mapeada

```rust
#[derive(sqlx::FromRow, Debug)]
pub struct RateRow {
    pub rates_id: i64,
    pub uuid: uuid::Uuid,
    pub providers_id: i64,
    pub currencies_id: i64,
    pub rate: Decimal,
    pub published_at: DateTime<Utc>,
    pub valid_from: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    pub is_active: bool,
    pub status: RatesStatus,
}

let row = sqlx::query_as!(
    RateRow,
    r#"SELECT rates_id, uuid, providers_id, currencies_id, rate,
              published_at, valid_from, valid_until, is_active,
              status as "status: RatesStatus"
       FROM rates
       WHERE providers_id = $1 AND currencies_id = $2
         AND is_active AND status = 'active'
       ORDER BY published_at DESC LIMIT 1"#,
    providers_id, currencies_id
)
.fetch_optional(pool)
.await?;
```

**Reglas para queries:**
- Por defecto filtrar `WHERE is_active` en lecturas públicas.
- Filtrar `WHERE status = 'active'` cuando aplique al workflow.
- En endpoints admin se puede bypassear (param `?include_inactive=true`).
- Resolver UUID externo → ID interno cuando el path/body trae UUID:
  ```rust
  let providers_id: i64 = sqlx::query_scalar!(
      "SELECT providers_id FROM providers WHERE uuid = $1 AND is_active",
      uuid_param
  ).fetch_one(pool).await?;
  ```

### `query_as` (no macro) para SQL dinámico

Cuando el SQL se construye dinámicamente (filtros opcionales en history endpoint), usar `QueryBuilder`:

```rust
let mut qb = QueryBuilder::<Postgres>::new(
    "SELECT id, rate, published_at FROM rates WHERE provider_id = "
);
qb.push_bind(provider_id);
if let Some(from) = q.from {
    qb.push(" AND published_at >= ").push_bind(from);
}
if let Some(to) = q.to {
    qb.push(" AND published_at <= ").push_bind(to);
}
qb.push(" ORDER BY published_at ASC");
let rows: Vec<RateRow> = qb.build_query_as().fetch_all(pool).await?;
```

## Transacciones

```rust
let mut tx = pool.begin().await?;
sqlx::query!("INSERT INTO ...").execute(&mut *tx).await?;
sqlx::query!("UPDATE ...").execute(&mut *tx).await?;
tx.commit().await?;
```

Todo importer masivo y todo billing crítico va dentro de una transacción.

## Tipos especiales

| PostgreSQL | Rust |
|---|---|
| `BIGINT IDENTITY` | `i64` |
| `UUID` | `uuid::Uuid` (feature `uuid` en sqlx) |
| `NUMERIC(28,12)` | `rust_decimal::Decimal` |
| `TIMESTAMPTZ` | `chrono::DateTime<Utc>` |
| `JSONB` | `serde_json::Value` o `sqlx::types::Json<T>` |
| `TEXT[]` | `Vec<String>` |
| `CITEXT` | `String` (case-insensitive lo maneja PG) |
| `ENUM` | derive `sqlx::Type` con `#[sqlx(type_name = "...", rename_all = "snake_case")]` |

### Enum dominio

```rust
#[derive(sqlx::Type, Debug, Clone, Serialize, Deserialize)]
#[sqlx(type_name = "provider_kind", rename_all = "snake_case")]
pub enum ProviderKind {
    CentralBank,
    CommercialBank,
    ExchangeHouse,
    P2p,
    Aggregator,
}
```

### Enum status por tabla (ADR 0006)

Cada tabla tiene su propio enum `{tabla}_status`. Definir el mismo nombre en Rust:

```rust
#[derive(sqlx::Type, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[sqlx(type_name = "providers_status", rename_all = "snake_case")]
pub enum ProvidersStatus {
    Active,
    Inactive,
    Maintenance,
    Deprecated,
}

#[derive(sqlx::Type, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[sqlx(type_name = "subscriptions_status", rename_all = "snake_case")]
pub enum SubscriptionsStatus {
    Active,
    PastDue,
    Canceled,
    Trialing,
    Paused,
}

// ... uno por tabla
```

Convención: el nombre del tipo Rust es `{Tabla}Status` en PascalCase, el `type_name` SQL es `{tabla}_status` en snake_case plural. Los valores siempre incluyen `Active`.

### UUID handling en API

El UUID es el identificador externo. Convertir entre `uuid::Uuid` y string para JSON:

```rust
use uuid::Uuid;

// Path extractor recibe UUID como string, parsear:
let uuid: Uuid = uuid_str.parse()
    .map_err(|_| AppError::Validation("UUID inválido".into()))?;

// Resolver a ID interno:
let providers_id: i64 = providers_repo::id_by_uuid(pool, uuid).await?
    .ok_or(AppError::NotFound("provider no encontrado".into()))?;

// El service hace todo internamente con i64. La respuesta vuelve a exponer UUID.
```

Cachear el lookup `uuid → {tabla}_id` en Redis con TTL largo (1h+) si es hot-path.

## Tests con `#[sqlx::test]`

```rust
#[sqlx::test(migrations = "./migrations")]
async fn insert_and_fetch_rate(pool: PgPool) {
    // pool apunta a una DB efímera limpia con migraciones aplicadas
    let id = repo::insert_rate(&pool, sample_rate()).await.unwrap();
    let fetched = repo::latest_rate(&pool, 1, "USD").await.unwrap().unwrap();
    assert_eq!(fetched.id, id);
}
```

Requiere `DATABASE_URL` apuntando a un Postgres con permisos `CREATE DATABASE`.

## Builds offline (CI)

```bash
cargo sqlx prepare  # genera .sqlx/ con los queries cacheados
git add .sqlx
```

En CI con `SQLX_OFFLINE=true`, las macros leen de `.sqlx/` sin necesidad de DB.

## Repository pattern

```
src/repository/
├── mod.rs
├── rates_repo.rs       # insert_rate, latest_rate, previous_rate, history_range
├── providers_repo.rs   # list_active, find_by_code, find_by_uuid, id_by_code, update_schedule
├── users_repo.rs       # find_by_email, find_by_uuid, id_by_email, ...
├── api_keys_repo.rs
└── ...
```

Cada función recibe `&PgPool` o `&mut Transaction<'_, Postgres>` (variante para uso transaccional).

**Funciones canónicas por repository (recomendadas):**

```rust
// Resolución externa (UUID público → ID interno)
pub async fn id_by_uuid(pool: &PgPool, uuid: Uuid) -> Result<Option<i64>, sqlx::Error>;

// Resolución por código natural (cuando aplique)
pub async fn id_by_code(pool: &PgPool, code: &str) -> Result<Option<i64>, sqlx::Error>;

// Lectura completa por UUID (devuelve None si no existe o is_active = false)
pub async fn find_by_uuid(pool: &PgPool, uuid: Uuid) -> Result<Option<EntityRow>, sqlx::Error>;

// Lectura por ID interno (uso interno, ignora is_active para acceso admin)
pub async fn find_by_id(pool: &PgPool, id: i64) -> Result<Option<EntityRow>, sqlx::Error>;

// Listado con filtro de active
pub async fn list_active(pool: &PgPool) -> Result<Vec<EntityRow>, sqlx::Error>;

// Soft-disable (no borrar)
pub async fn deactivate(pool: &PgPool, id: i64) -> Result<(), sqlx::Error>;
//   UPDATE {tabla} SET is_active = false WHERE {tabla}_id = $1

// Cambio de status workflow
pub async fn update_status(pool: &PgPool, id: i64, status: EntityStatus) -> Result<(), sqlx::Error>;
```

Estas funciones canónicas existen en cada repository por convención — devs e IA saben qué buscar sin necesidad de re-leer el código completo.
