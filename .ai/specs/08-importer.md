# Spec 08 — Bulk Importer (CSV/TSV/PSV/TXT)

> **Stack HTTP:** Axum (ver [ADR 0005](../decisions/0005-framework-axum.md)). El endpoint admin usa `axum::extract::Multipart`.

## Objetivo

Cargar histórico masivo de tasas (años de datos) sin saturar memoria, validando cada fila, soportando los 4 formatos delimitados, dejando trazabilidad en `bulk_imports`.

## Formatos soportados

| Formato | Delimitador | Detección |
|---|---|---|
| CSV | `,` | extensión `.csv` |
| TSV | `\t` | extensión `.tsv` |
| PSV | `\|` | extensión `.psv` |
| TXT | configurable (default `,`) | extensión `.txt` + query param `delimiter` |

## Schema esperado del archivo

Por defecto (cada provider puede sobrescribir vía `parse_bulk`):

```
date,currency,rate,inverted_rate
2024-01-02,USD,35.8421,0.0279
2024-01-02,EUR,39.1273,0.0256
2024-01-03,USD,35.9012,
```

- `date`: ISO 8601 (`YYYY-MM-DD` o `YYYY-MM-DDTHH:MM:SSZ`). Se interpreta como `published_at`.
- `currency`: ISO 4217 uppercase (validado contra tabla `currencies`).
- `rate`: NUMERIC válido (parseado a `Decimal`).
- `inverted_rate`: opcional (si vacío, se calcula como `1/rate`).

Cabecera obligatoria. Comentarios con `#` al inicio de línea ignorados.

## Crate

```toml
csv = "1.3"
tokio = { version = "1", features = ["fs", "io-util"] }
tokio-stream = "0.1"
tokio-util = { version = "0.7", features = ["io"] }
```

## API admin

### Endpoint

```
POST /admin/providers/{code}/import
Content-Type: multipart/form-data

field: file=<binary>
field: format=csv|tsv|psv|txt
field: delimiter=,           (solo si format=txt)
field: dry_run=true|false
```

Respuesta:

```json
{
  "data": {
    "import_id": 42,
    "status": "processing",
    "rows_total_estimated": 1825
  }
}
```

### Polling

```
GET /admin/imports/{id}
```

```json
{
  "data": {
    "id": 42,
    "status": "completed",
    "rows_ok": 1820,
    "rows_err": 5,
    "started_at": "...",
    "ended_at": "...",
    "error_log_url": "/admin/imports/42/errors"
  }
}
```

## Implementación (streaming)

```rust
pub async fn import_bulk(
    db: &PgPool,
    provider: Arc<dyn ExchangeProvider>,
    import_id: i64,
    mut stream: impl AsyncRead + Unpin,
    delimiter: u8,
) -> Result<ImportSummary, AppError> {
    let mut reader = csv_async::AsyncReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(true)
        .create_deserializer(stream);

    let mut tx = db.begin().await?;
    let mut ok = 0i64;
    let mut err = 0i64;
    let mut errors: Vec<ImportError> = Vec::new();
    let mut batch: Vec<RawRate> = Vec::with_capacity(500);

    while let Some(record) = reader.records().next().await {
        match parse_record(record, &provider) {
            Ok(rate) => {
                batch.push(rate);
                if batch.len() >= 500 {
                    insert_batch(&mut tx, &provider, &batch).await?;
                    ok += batch.len() as i64;
                    batch.clear();
                    bulk_imports_repo::update_progress(&mut tx, import_id, ok, err).await?;
                }
            }
            Err(e) => {
                err += 1;
                errors.push(e);
                if errors.len() > 1000 {
                    bulk_imports_repo::append_errors(&mut tx, import_id, &errors).await?;
                    errors.clear();
                }
            }
        }
    }
    if !batch.is_empty() {
        insert_batch(&mut tx, &provider, &batch).await?;
        ok += batch.len() as i64;
    }
    bulk_imports_repo::complete(&mut tx, import_id, ok, err).await?;
    tx.commit().await?;

    Ok(ImportSummary { ok, err })
}
```

## Validaciones por fila

1. `currency` existe en `currencies`.
2. `date` es válida.
3. `rate > 0`.
4. No duplica `(provider_id, currency, published_at)` (UPSERT vía `ON CONFLICT DO NOTHING` o `UPDATE`).
5. Si la fecha es futura → error.
6. Si la fecha es feriado del país → warning (no error) — algunos importadores son retroactivos.

## ON CONFLICT strategy

```sql
INSERT INTO rates (...) VALUES (...)
ON CONFLICT (provider_id, currency, published_at) DO UPDATE
SET rate = EXCLUDED.rate,
    inverted_rate = EXCLUDED.inverted_rate,
    fetched_at = now()
WHERE rates.source_hash IS DISTINCT FROM EXCLUDED.source_hash;
```

Esto permite re-importar el mismo CSV de forma idempotente y corregir errores históricos.

## Validity windows en histórico

Para cada fila importada, calcular `valid_from`/`valid_until` con `provider.validity_window(published_at)` antes de insertar.

## CLI offline (`src/bin/importer.rs`)

```bash
cargo run --bin importer -- \
    --provider ve_bcv \
    --file ./historico_bcv_2020-2024.csv \
    --format csv \
    --delimiter ,
```

Útil para imports grandes (>100MB) sin pasar por HTTP. Mismo motor.

## Tamaño máximo y límites

- HTTP multipart: 50 MB. En Axum aplicar via `tower_http::limit::RequestBodyLimitLayer` o `DefaultBodyLimit`:
  ```rust
  use axum::extract::DefaultBodyLimit;

  Router::new()
      .route("/admin/providers/{code}/import", post(import_handler))
      .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
  ```
- CLI offline: ilimitado (streaming).
- Batch size: 500 filas por INSERT.
- Si `rows_err > 10%` del total → marcar import como `partial`, no `completed`.

## Handler Axum (ejemplo)

```rust
use axum::extract::{Multipart, State, Path};

pub async fn import_handler(
    State(state): State<AppState>,
    UserAuth(user): UserAuth,
    Path(provider_code): Path<String>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<ImportResponse>), AppError> {
    require_role(&user, UserRole::Admin)?;

    let mut format = ImportFormat::Csv;
    let mut file_field: Option<axum::extract::multipart::Field> = None;

    while let Some(field) = multipart.next_field().await
        .map_err(|e| AppError::Validation(e.to_string()))? {
        match field.name() {
            Some("format") => {
                format = field.text().await?.parse()?;
            }
            Some("file") => { file_field = Some(field); }
            _ => {}
        }
    }

    let field = file_field.ok_or(AppError::Validation("file requerido".into()))?;
    let import_id = importer::start_async(&state, &provider_code, user.id, format, field).await?;

    Ok((StatusCode::ACCEPTED, Json(ImportResponse { import_id, status: "processing" })))
}
```

## Tracking en DB

`bulk_imports` registra todo. `error_log` JSONB acumula:

```json
{
  "errors": [
    {"row": 142, "field": "currency", "value": "USX", "reason": "currency not in catalog"},
    {"row": 287, "field": "rate", "value": "abc", "reason": "invalid decimal"}
  ]
}
```

## Auth

Solo `admin` o `developer` pueden invocar `/admin/providers/{code}/import`. La key debe tener scope `import:write`.
