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

Por defecto (cada formato de proveedor se declara como spec nativa versionada, no en código del provider):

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

## Native bulk formats per provider — declarative + versioned

Los bancos centrales publican su histórico en **su propio layout** (BCV: un `.xls` trimestral con una hoja por día; otros: CSV con preámbulo, monedas pivotadas en columnas, Latin-1, etc.). En vez de exigir que el admin lo convierta al CSV genérico, cada provider declara uno o más **formatos nativos versionados** en la tabla `bulk_format_versions` (migración `20261002000000_bulk_format_versions.sql`). El motor `src/importer/native_parser.rs` interpreta el JSONB `spec`; **soportar un layout nuevo es una fila de seed, no Rust nuevo**.

### Tabla `bulk_format_versions`

| Columna | Notas |
|---|---|
| `bulk_format_versions_id`, `uuid`, `is_active`, `status`, timestamps | ADR 0006 |
| `providers_id` | FK `ON DELETE CASCADE` |
| `version_label` | `v1`, `v2`, … — `UNIQUE (providers_id, version_label)` |
| `spec` | JSONB declarativo (abajo) |
| `introduced_date` | primera fecha de publicación cubierta por el layout |
| `deprecated_date` | `NULL` = versión vigente |

`bulk_imports` gana `bulk_format_versions_id` (qué versión parseó el job) y `dry_run`; `import_format` gana el valor `native`.

### Versionado

Una versión publicada **no se edita**. Si el banco cambia headers/columnas: se inserta `v{N+1}` con su `introduced_date` y la anterior recibe `deprecated_date`. El dispatcher usa la versión explícita (`format_version=v{N}`, aunque esté deprecada — archivos legacy) o, si no se pasa, la vigente (`deprecated_date IS NULL`, `introduced_date` más reciente).

### Shape del `spec`

```jsonc
{
  "format_label": "BCV — Tipo de Cambio de Referencia SMC",   // metadata para humanos
  "format_url":   "https://www.bcv.org.ve/estadisticas/tipo-cambio-de-referencia-smc",
  "notes":        "…",
  "container":    "spreadsheet",        // "delimited" (default) | "spreadsheet" (XLS/XLSX/ODS, autodetectado)
  "encoding":     "utf-8",              // solo delimited: "utf-8" (default, BOM tolerado) | "latin1"
  "delimiter":    ",",                  // solo delimited: un carácter ("\\t" para tab)
  "sheets":       "all",                // solo spreadsheet: "all" (default) | "first"
  "header_row":   9,                    // fila (1-based) con los encabezados
  "skip_rows":    1,                    // filas a saltar entre el header y el primer dato
  "timezone":     "America/Caracas",    // ancla las fechas sin hora a medianoche local (default UTC)
  "published_at_cell": {"cell": "D5", "format": "Fecha Valor: %d/%m/%Y"},  // fecha por hoja desde una celda
  "stop_when":    {"position": 2, "prefix": "NOTA"},   // corta la hoja al encontrar el pie
  "redenominations": [{"before": "2021-10-01", "divide_by": "1000000"}],   // opcional, ver "Reconversiones"
  "columns": [
    {
      "position":    2,                 // columna 1-based
      "source_name": "",                // header esperado ("" = no se valida)
      "type":        "currency_code",   // date | decimal | string | currency_code | ignored
      "format":      null,              // date: patrón strftime; decimal (texto): {"thousands": ".", "decimal": ","}
      "maps_to":     "currency",        // currency | rate | inverted_rate | published_at | rate[currency=USD]
      "required":    true,
      "on_unknown":  "skip",            // currency_code: "error" (default) | "skip"
      "notes":       "…"
    }
  ]
}
```

Reglas de validación del spec (se rechaza al cargarlo):

- Hace falta o un par `currency` + `rate`, o columnas pivotadas `rate[currency=XXX]` (una por moneda) — no ambos.
- Hace falta una columna `published_at` o `published_at_cell`.
- El `type` debe ser coherente con `maps_to` (`rate*` → `decimal`, `currency` → `currency_code`, `published_at` → `date`).

### Motor

1. **Carga**: delimited se decodifica (UTF-8/Latin-1) y se parsea en memoria; spreadsheet usa `calamine` (MIT) y conserva una hoja por worksheet, re-anclada a `A1`. Los archivos oficiales son chicos (BCV ≈ 300 KB/trimestre), por eso el path nativo carga en memoria; el genérico sigue siendo streaming.
2. **Headers**: cada `source_name` se compara (case/espacios-insensitive) con la celda de `header_row` en su `position`. El dispatcher valida la **primera hoja antes de aceptar el upload** → `400 native-format-header-mismatch` con `missing` / `unexpected`. Hojas siguientes que no calcen se registran como error de hoja (`row_n = 0`) y se saltan.
3. **Filas**: se ignoran filas vacías; `stop_when` corta; números de planilla (IEEE double) pasan a `Decimal` por su representación decimal más corta (los dígitos que muestra la planilla, ADR 0002). Celdas inválidas → `{sheet, row_n, column, value, message}` en `error_log`.
4. **Monedas**: whitelist = monedas activas del provider en `provider_currencies` (más estricto que "existe en `currencies`": evita ingerir, p. ej., el ARS que trae la planilla del BCV en un provider que no lo publica).

### Errores del dispatcher (`POST /admin/providers/{code}/import`, `format=native`)

| `type` | Cuándo |
|---|---|
| `native-format-no-version` | El provider no tiene versión vigente |
| `native-format-version-not-found` | `format_version` explícito inexistente |
| `native-format-header-mismatch` | Headers del archivo ≠ `columns[].source_name` (incluye `missing` / `unexpected`) |
| `native-format-unreadable` | El archivo no se puede decodificar con el `container`/`encoding` del spec |

### Reconversiones

Las filas con fecha local anterior a `before` están en la unidad vieja: la tasa se divide entre `divide_by` (y la inversa se multiplica) antes de calcular `source_hash`. La cifra original queda en `rates.raw` (`original_rate`, `redenomination_factor`).

Solo sirve cuando el código ISO **no cambió**, como `VES` el 01/10/2021 (seis ceros menos). `VED` designa la unidad nueva y no reemplazó a `VES`, así que no se usa. `VEF` y `VEB` sí son monedas distintas, pero ningún libro publicado llega a ellas (el primero es de marzo de 2020).

### Archivos de la fuente (`HistoryArchive`)

Un provider puede exponer los archivos que publica su fuente (`history_archive()`); hoy solo `ve_bcv`. La importación es la misma que la de un archivo subido.

| Ruta | Permiso |
|---|---|
| `GET /admin/import-formats` | `imports:read` |
| `GET /admin/imports` (últimas 100, sin `error_log` ni `change_log`) | `imports:read` |
| `GET /admin/providers/{code}/history-files` | `imports:read` |
| `POST /admin/providers/{code}/history-files/import` ← `{"file", "dry_run"?}` | `imports:write` |

- Los nombres se leen del listado del BCV, no se deducen: `2_1_2a21_smc.xls` y `2_1_2c23_smc.xls` existen pero están incompletos; los buenos son `2_1_2a21_smc_58.xls` y `2_1_2c23_smc_60.xls`.
- El cliente solo envía el nombre. Si no cumple el patrón es 404 sin llamar a la fuente; la URL se arma con una base fija.
- Si la fuente no responde: 502.

### Qué cambia en `rates`

Toda importación guarda su efecto en `bulk_imports`; con `dry_run` es el efecto **esperado**, comparando con lo guardado en ese momento:

- `rates_new`, `rates_changed`, `rates_unchanged`: agregadas, sobrescritas con otro valor e iguales. `NULL` si el job no terminó o es anterior a estas columnas.
- `change_log`: `{"changes": [{currency, trade_side, value_date, old_rate, new_rate}], "truncated"}`, máx. 1000. Es el único registro del valor anterior.

Los contadores salen en `GET /admin/imports` y `GET /admin/imports/{id}`; la lista, solo en el segundo. El valor anterior se lee con la fila bloqueada, en la misma transacción que escribe. No se usa `RETURNING old`: exige Postgres 18 y producción usa el 15. Si solo difieren los metadatos (`source_hash`, `raw`) cuenta como igual.

### Seed BCV v2 (vigente)

`20270102000000_seed_bcv_bulk_format_v2.sql`: igual que v1 más la reconversión de 2021. v1 queda deprecada.

### Seed BCV v1

`20261002010000_seed_bcv_bulk_format_v1.sql`: hoja por día, `Fecha Valor` en `D5` como `published_at` (misma convención que el scraper), tasa = columna G `Venta (ASK) Bs./M.E.` — la cifra que publica el home del BCV (USD 871,3689 para fecha valor 05/10/2026 en ambas fuentes). Fixture en `tests/fixtures/bcv/historical/v1/`.

El provider `ve_bcv` reutiliza este mismo spec (la v2; `history_spec()` en `src/providers/ve/bcv.rs`, un test verifica que coincide con el seed) para leer en vivo el XLS del trimestre en curso (y el anterior si aún no tiene una tasa vigente) cuando `FetchContext::include_history` está activo — solo en el path sin DB, para distinguir la tasa vigente de la publicada por adelantado. El scheduler sigue leyendo solo el home.

## Decisiones de implementación (2026-10-02)

Precisan o corrigen el borrador de arriba:

- **ON CONFLICT**: la constraint real es `(providers_id, currencies_id, published_at)`. `rates_repo::upsert_rate` actualiza `rate`, `inverted_rate`, ventana de validez, `source_hash`, `raw` y `fetched_at` solo `WHERE rates.source_hash IS DISTINCT FROM EXCLUDED.source_hash`. El hash es `{currency}|{rate}|{published_at}` (`providers::rate_source_hash`), el mismo que usa el scrape, así que reimportar un dato ya scrapeado es no-op.
- **Fechas futuras**: se aceptan hasta **7 días** adelante. El BCV publica el viernes la tasa del lunes ("fecha valor"); "fecha futura → error" rechazaría datos reales.
- **Estado final** (contrato del enum `import_progress`): `completed` = sin errores de fila ni de hoja y con todas las tasas guardadas, `failed` = error fatal, ninguna fila válida o ninguna tasa guardada, `partial` = el resto. Una tasa que la base rechaza va en `error_log` con `row_n` 0, su moneda y su fecha; la causa, solo al log del servidor. Reemplaza la regla "> 10 % de errores → partial".
- **`error_log`** inline en `GET /admin/imports/{id}` (`{"errors": [...], "truncated": bool, "rows_skipped": n}`, máx. 1000 errores); no hay endpoint `/errors` aparte.
- **Caché**: si la importación por HTTP escribió tasas, se borra la caché del provider y se recalcula el promedio.
- **Batching**: progreso en `bulk_imports` cada 500 filas; las filas se escriben con un statement por fila (sin multi-row `INSERT` todavía).
- **Auth interina**: hasta Fase 4, `/admin/*` se protege con `ADMIN_API_TOKEN` (bearer, ≥ 32 caracteres, comparación en tiempo constante). Sin token, las rutas no se montan. `users_id = 0` (`SYSTEM_USERS_ID`) en `bulk_imports` hasta que exista `users`.
- **Upload**: el multipart se vuelca a un archivo temporal (`IMPORT_SPOOL_DIR`), se valida y se procesa en una tarea en segundo plano (`202 Accepted`); el archivo se borra al terminar.
- **CLI**: `cargo run --bin importer -- --provider … --file … [--format …] [--delimiter …] [--format-version …] [--dry-run]`. Imprime el resumen JSON; exit code ≠ 0 si el job quedó `failed`.
