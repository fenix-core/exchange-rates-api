# Spec 04 — Diseño REST API

> **Estado (2026-12-27):** OpenAPI con `utoipa` y los filtros RSQL están planeados, no construidos. Las rutas que existen están en [`current-state.md`](../context/current-state.md).

## Versionado

- Prefijo `/v1/...` en todas las rutas públicas. Breaking changes → `/v2/...` en paralelo.
- Header de respuesta `X-Api-Version: 1` para debugging.
- Endpoints administrativos bajo `/admin/...` con auth elevada.

## Estructura de rutas

### Públicas (rates)

```
GET  /v1                                              # info de la API
GET  /v1/countries                                    # lista de países activos
GET  /v1/{country}                                    # lista de providers del país
GET  /v1/{country}/{provider}                         # todas las tasas vigentes del provider
GET  /v1/{country}/{provider}/{currency}              # tasa actual de una moneda
GET  /v1/{country}/{provider}/{currency}/history      # histórico (query: from, to, granularity)
GET  /v1/public/widget/{country}/{provider}           # widget embebible (cacheado, ETag)
POST /v1/convert                                      # conversión (Fase 6, paid)
```

`{country}` = ISO2 lowercase (`ve`, `ar`, `co`).
`{provider}` = código del provider sin prefijo país (`bcv`, `bcra`, `banrep`).
`{currency}` = ISO 4217 lowercase (`usd`, `eur`, `cny`).

### Auth y cuenta

```
POST /auth/register
POST /auth/login
POST /auth/refresh
POST /auth/logout
POST /auth/forgot-password
POST /auth/reset-password
GET  /me
PATCH /me
GET  /me/usage
GET  /me/keys
POST /me/keys                                         # crear API key
DELETE /me/keys/{id}                                  # revocar
GET  /me/subscription
POST /me/subscription/checkout                        # inicia flujo Stripe/MP
POST /me/subscription/cancel
```

### Developer License (Fase 4)

```
GET  /me/license
POST /me/license/keys                                 # emitir subkey
DELETE /me/license/keys/{id}                          # revocar subkey
GET  /me/license/usage                                # uso desagregado por subkey
```

### Webhooks (Fase 4)

```
GET    /me/webhooks
POST   /me/webhooks
PATCH  /me/webhooks/{id}
DELETE /me/webhooks/{id}
GET    /me/webhooks/{id}/deliveries
POST   /me/webhooks/{id}/test                         # dispara evento de prueba
```

### Plugins (Fase 4)

```
POST /plugins/{shopify|prestashop|woocommerce}/activate
POST /plugins/{shopify|prestashop|woocommerce}/deactivate
```

### Admin

```
POST /admin/scheduler/reload
GET  /admin/providers
POST /admin/providers
PATCH /admin/providers/{code}
POST /admin/providers/{code}/import                   # multipart streaming bulk
GET  /admin/imports                                   # últimas importaciones
GET  /admin/imports/{id}
GET  /admin/import-formats                            # providers con formato nativo
GET  /admin/providers/{code}/history-files            # archivos que lista la fuente
POST /admin/providers/{code}/history-files/import     # {file, dry_run?}: descargar de la fuente e importar
GET  /admin/users
POST /admin/users                                     # {email, password, locale?} → 201, sin roles de staff
PATCH /admin/users/{id}                               # cambiar rol, banear
```

## Convenciones de respuesta

### Éxito

```json
{
  "data": { ... },
  "meta": { "request_id": "...", "ts": "2026-05-02T12:34:56Z" }
}
```

Para listas:

```json
{
  "data": [ ... ],
  "meta": {
    "request_id": "...",
    "ts": "...",
    "page": { "size": 20, "next_cursor": "..." }
  }
}
```

### Error (RFC 7807 problem+json)

```http
HTTP/1.1 429 Too Many Requests
Content-Type: application/problem+json
Retry-After: 42
```

```json
{
  "type": "https://api.dolaraldia.com/errors/quota-exceeded",
  "title": "Quota exceeded",
  "status": 429,
  "detail": "Has consumido tu cuota diaria de 1000 requests.",
  "instance": "/v1/ve/bcv/usd",
  "request_id": "01J...",
  "retry_after_s": 42
}
```

### Códigos de estado

| Código | Cuándo |
|---|---|
| 200 | Lectura exitosa |
| 201 | Recurso creado (POST) |
| 204 | Borrado / acción sin body |
| 400 | Validación (parámetros inválidos) |
| 401 | Sin auth o token inválido |
| 403 | Auth válida pero sin permiso (scope, country) |
| 404 | Recurso no existe |
| 409 | Conflicto (ej. email ya registrado) |
| 422 | Body bien formado pero semánticamente inválido |
| 429 | Quota excedida → siempre con `Retry-After` |
| 500 | Error interno (loguear con request_id) |
| 502 | Provider externo falló (BCV caído) |
| 503 | Mantenimiento programado |

## Paginación

**Cursor-based** para histórico (`?cursor=...&limit=50`). `limit` máx 200.

**Page-based** solo para admin (`?page=1&page_size=20`).

## Filtros y query params

### Convenciones generales

- Snake_case en query params (`?from=2025-01-01&granularity=daily`).
- Fechas ISO 8601 (`2026-05-02T12:00:00Z` o `2026-05-02`).
- Listas simples: separadas por coma (`?currencies=usd,eur,cny`).

### Filtros complejos: RSQL

Para endpoints de listado (history, /admin/*, /me/keys, /me/license/usage) usamos **RSQL** (Restful Service Query Language) — un mini-lenguaje compacto de filtros expresables como query param único.

#### Operadores soportados

| Operador | Significado | Ejemplo |
|---|---|---|
| `==` | igual | `currency==USD` |
| `!=` | distinto | `currency!=EUR` |
| `=gt=` / `>` | mayor que | `rate=gt=30` |
| `=ge=` / `>=` | mayor o igual | `published_at>=2026-01-01` |
| `=lt=` / `<` | menor que | `rate=lt=40` |
| `=le=` / `<=` | menor o igual | `published_at<=2026-12-31` |
| `=in=` | dentro de lista | `currency=in=(USD,EUR,CNY)` |
| `=out=` | fuera de lista | `provider=out=(ve_bcv)` |
| `=like=` | LIKE SQL (con `*` como wildcard) | `name=like=acme*` |
| `;` o `and` | AND lógico | `currency==USD;rate=gt=30` |
| `,` o `or` | OR lógico | `currency==USD,currency==EUR` |
| `()` | agrupación | `(currency==USD,currency==EUR);rate>30` |

#### Ejemplo de uso

```
GET /v1/ve/bcv/usd/history?filter=published_at>=2026-01-01;published_at<=2026-12-31;rate=gt=35
GET /admin/imports?filter=status==failed;rows_err=gt=100
GET /me/license/usage?filter=client_label=like=acme*;period==2026-05
```

#### Crate Rust

`rsql-rs` (o implementación propia con `nom` / `pest`). Convertir el AST de RSQL a `sqlx::QueryBuilder<Postgres>`:

```rust
use rsql_rs::parser::parse;
use rsql_rs::ast::Node;

pub fn rsql_to_sql(filter: &str, allowed_fields: &[&str]) -> Result<(String, Vec<Value>), AppError> {
    let ast = parse(filter).map_err(|e| AppError::Validation(format!("RSQL inválido: {e}")))?;
    let mut builder = SqlBuilder::new(allowed_fields);
    builder.visit(&ast)?;
    Ok((builder.sql(), builder.bindings()))
}
```

**Whitelist obligatoria de campos** — para evitar SQL injection y queries arbitrarias, cada endpoint declara qué campos son filtrables:

```rust
const HISTORY_FILTER_FIELDS: &[&str] = &["published_at", "rate", "currency", "valid_from"];

let (where_sql, params) = rsql_to_sql(&q.filter.unwrap_or_default(), HISTORY_FILTER_FIELDS)?;
```

Si el cliente intenta filtrar por un campo no whitelistado → 400 con detalle.

### Sorting

Query param `sort` con sintaxis `field` (asc) o `-field` (desc). Múltiples separados por coma:

```
?sort=-published_at,currency
```

Whitelist de campos sortables igual que con RSQL.

## Headers requeridos / opcionales

| Header | Uso |
|---|---|
| `Authorization: Bearer <jwt>` | JWT para `/me/*` |
| `X-Api-Key: prefix_secret` | API key para `/v1/*` |
| `X-Plugin-Token: <token>` | Plugin keys (alt a X-Api-Key) |
| `X-Request-Id` | Inyectado por middleware si no viene |
| `X-Idempotency-Key` | Para POST que muten estado (billing) |
| `If-None-Match` | Conditional GET (widget) |

## Respuestas de tasa (DTO `RateResponse`)

```json
{
  "data": {
    "source": "ve_bcv",
    "country": "VE",
    "currency": "USD",
    "base_currency": "VES",
    "rate": "36.4250",
    "inverted_rate": "0.0274537",
    "published_at": "2026-05-02T16:00:00-04:00",
    "valid_from": "2026-05-03T08:00:00-04:00",
    "valid_until": "2026-05-06T07:59:59-04:00",
    "previous": {
      "rate": "36.1830",
      "published_at": "2026-04-30T16:00:00-04:00"
    },
    "change": {
      "amount": "0.2420",
      "percent": "0.6688",
      "direction": "up"
    }
  },
  "meta": { "request_id": "...", "ts": "..." }
}
```

`direction` ∈ `up`, `down`, `same`, `unknown`.

**Importante:** todos los valores numéricos como **string** para evitar pérdida de precisión en JSON parsers JS. Ver [decisions/0002-decimal-precision.md](../decisions/0002-decimal-precision.md).

### Tasa vigente vs próxima (`?next=true`) — implementado 2026-10-03

Algunas fuentes publican antes de que la tasa rija (BCV: el viernes 16:00 publica la del lunes 08:00). En `GET /v1/{country}/{provider}[/{currency}]`:

- **Default**: la tasa **en vigor ahora** (`valid_from <= now`). Si además hay una publicada que todavía no rige, la respuesta trae `next_valid_from` (y `valid_until` = ese mismo instante) para que el cliente ofrezca el toggle "próxima tasa".
- **`?next=true`**: la próxima tasa ya publicada (la de menor `valid_from > now`), comparada (`previous_rate`, `percent_difference`, `status`) contra la vigente. `404` si todavía no se publicó ninguna.
- Si no hay ninguna en vigor (instalación nueva un viernes a la noche) se sirve la más próxima; su `valid_from` lo deja explícito.

Campos agregados al DTO actual (omitidos cuando no aplican): `valid_from`, `valid_until`, `next_valid_from`. La cache separa vigente y próxima y nunca vive más allá del momento en que cambia la respuesta (`next_valid_from`).

### Fechas de publicación y vigencia — implementado 2026-10-03 (ADR 0013, etapa 1)

Cada tasa trae ambas fechas:

| Campo | Significado | BCV (publica vie 16:00 la del lunes) |
|---|---|---|
| `published_at` | instante real de publicación ("fecha de operación") | `2026-10-02T20:00:00Z` |
| `value_date` | fecha local desde la que rige ("fecha valor") | `2026-10-05` |
| `valid_from` | instante de entrada en vigencia | `2026-10-05T12:00:00Z` (08:00 Caracas) |
| `timestamp` | **compatibilidad `/v1`**: fecha valor a medianoche local para fuentes `value_date`, `published_at` para el resto. Deprecado — usar los campos de arriba | `2026-10-05T04:00:00Z` |

### GET condicional

Las respuestas de tasas, histórico y feriados llevan `ETag` (débil) y `Cache-Control: public, max-age=N`. Con `If-None-Match` igual al `ETag` la API responde `304 Not Modified` sin cuerpo. En tasas, `max-age` = 60 s acotado al próximo cambio de vigencia (`next_valid_from` / `valid_from` futuro). Es el canal base para clientes que solo pueden hacer polling (plugins PHP, ERPs on-premise).

### Promedio (`?promedio=true`, alias `/average`) — implementado 2026-10-03

`?promedio=true` (o `avg=true` / `average=true`) en `GET /v1/{country}/{provider}[/{currency}]` agrega el promedio del país (proveedores con `affects_average`, spec 15): filas `{MONEDA}_AVERAGE` en el listado, objeto `average` en una tasa individual. `/v1/ve/average` es alias de `/v1/ve/promedio`.

### Feriados

`GET /v1/{country}/holidays?year=YYYY` (default: año actual) → `{"data": [{"date": "2026-01-01", "name": "Año Nuevo"}], "meta": {"country": "VE", "year": 2026, "total": 12}}`. País desconocido → 404; país sin feriados cargados → 200 con lista vacía.

## Caching HTTP

- Endpoints públicos de tasas: `Cache-Control: public, max-age=60` + `ETag` basado en `(provider_id, currency, published_at)`.
- Widget: `Cache-Control: public, max-age=300, stale-while-revalidate=600` + ETag (`max-age` recortado al próximo cambio de vigencia).

### Widget (`/v1/public/widget/{country}/{provider}`)

Vista compacta de las tasas en vigor para embeds de terceros (`src/v1/widget.rs`). Query: `currencies=usd,eur` (subconjunto en ese orden; desconocida → 400), `trade_side`, `format=json|html`, y solo para HTML `theme=auto|light|dark` y `lang=es|en`.

```json
{ "source": "ve_bcv", "name": "BCV", "country": "VE", "base_currency": "VES", "source_url": "https://www.bcv.org.ve/",
  "rates": [ { "currency": "USD", "rate": "866.5612", "change_percent": "0.43", "direction": "up",
               "published_at": "…", "valid_from": "…", "next_valid_from": "…" } ] }
```

`format=html` devuelve una tarjeta autocontenida (CSS inline, sin JS) para `<iframe src="https://api…/v1/public/widget/ve/bcv?format=html" width="320" height="200" style="border:0">`.
- `/me/*`: `Cache-Control: private, no-store`.

## Documentación OpenAPI / Swagger UI

> Stack basado en **Axum** — ver [ADR 0005](../decisions/0005-framework-axum.md).

### Stack

- `utoipa` — derive macros para generar OpenAPI 3.1 schema desde anotaciones en handlers.
- `utoipa-axum` — integración con Axum (genera paths del Router automáticamente).
- `utoipa-swagger-ui` — sirve Swagger UI estático embebido.

### Dependencias

```toml
utoipa = { version = "5", features = ["axum_extras", "chrono", "decimal", "uuid"] }
utoipa-axum = "0.2"
utoipa-swagger-ui = { version = "8", features = ["axum"] }
```

### Anotación en handlers (Axum)

```rust
#[utoipa::path(
    get,
    path = "/v1/{country}/{provider}/{currency}",
    tag = "rates",
    params(
        ("country" = String, Path, description = "ISO2 lowercase", example = "ve"),
        ("provider" = String, Path, description = "Código del provider", example = "bcv"),
        ("currency" = String, Path, description = "ISO 4217 lowercase", example = "usd"),
    ),
    responses(
        (status = 200, body = RateResponse, description = "Tasa actual"),
        (status = 404, body = ProblemDetails, description = "Provider o moneda no encontrada"),
        (status = 429, body = ProblemDetails, description = "Quota excedida", headers(("Retry-After" = i64))),
    ),
    security(("api_key" = []))
)]
pub async fn get_rate(
    State(state): State<AppState>,
    Path((country, provider, currency)): Path<(String, String, String)>,
) -> Result<Json<RateResponse>, AppError> {
    // ...
}
```

Nota: en Axum **no se usa** `#[get("...")]` ni `#[post("...")]` — el path se declara en el `Router::route(...)`. Con `utoipa-axum::OpenApiRouter` el path queda sincronizado entre routing y schema OpenAPI sin duplicación.

### Schema agregado con `OpenApiRouter`

Con `utoipa-axum`, el `Router` y el schema se construyen de forma unificada:

```rust
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

#[derive(OpenApi)]
#[openapi(
    components(schemas(
        RateResponse, RatesListResponse, ProblemDetails, ChangeInfo,
        LoginPayload, LoginResponse, CreateKeyPayload, CreateKeyResponse,
        // ...
    )),
    tags(
        (name = "rates", description = "Consulta de tasas de cambio"),
        (name = "auth", description = "Autenticación y refresh tokens"),
        (name = "me", description = "Recursos del usuario autenticado"),
        (name = "admin", description = "Endpoints administrativos"),
    ),
    info(
        title = "Exchange Rates API",
        version = env!("CARGO_PKG_VERSION"),
        description = "API multi-país de tasas de cambio con histórico, alertas y suscripciones.",
        contact(name = "Soporte", email = "soporte@dolaraldia.com"),
        // Licencia publicada en el OpenAPI / Swagger. Mantener sincronizada con
        // `Cargo.toml` y `LICENSE` — ver ADR 0012.
        license(name = "BUSL-1.1", url = "https://spdx.org/licenses/BUSL-1.1.html"),
    ),
    servers(
        (url = "https://api.dolaraldia.com", description = "Producción"),
        (url = "http://localhost:8181", description = "Desarrollo local"),
    ),
    security(
        ("api_key" = []),
        ("jwt" = []),
    ),
    modifiers(&SecurityAddon),
)]
pub struct ApiDoc;

pub fn build_app(state: AppState) -> Router {
    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(v1::rates::get_rate))
        .routes(routes!(v1::rates::get_rates_for_provider))
        .routes(routes!(v1::rates::get_rate_history))
        .routes(routes!(auth::handlers::login))
        .routes(routes!(auth::handlers::register))
        .routes(routes!(me::handlers::create_key))
        // ... etc
        .with_state(state)
        .split_for_parts();

    router.merge(SwaggerUi::new("/docs").url("/openapi.json", api))
}

struct SecurityAddon;
impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut openapi::OpenApi) {
        let components = openapi.components.as_mut().unwrap();
        components.add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-Api-Key"))),
        );
        components.add_security_scheme(
            "jwt",
            SecurityScheme::Http(HttpBuilder::new()
                .scheme(HttpAuthScheme::Bearer)
                .bearer_format("JWT").build()),
        );
    }
}
```

### Endpoints expuestos

```rust
use utoipa_swagger_ui::SwaggerUi;

router.merge(SwaggerUi::new("/docs").url("/openapi.json", api))
```

| Path | Contenido |
|---|---|
| `/docs` | Swagger UI interactivo |
| `/openapi.json` | Spec OpenAPI 3.1 en JSON |
| `/openapi.yaml` | Spec OpenAPI 3.1 en YAML (opcional) |

### Generar SDKs cliente

`openapi.json` se commitea en cada release. Permite generar clientes con `openapi-generator-cli`:

```bash
openapi-generator-cli generate -i openapi.json -g typescript-axios -o sdks/typescript
openapi-generator-cli generate -i openapi.json -g python -o sdks/python
openapi-generator-cli generate -i openapi.json -g rust -o sdks/rust-client
```

### Convenciones para mantener el schema actualizado

1. Cada handler nuevo **debe** tener `#[utoipa::path]` — chequeado en code review.
2. Cada DTO nuevo **debe** derivar `ToSchema`.
3. Agregar el handler a la lista `paths(...)` en `ApiDoc`.
4. Agregar el DTO a la lista `components(schemas(...))`.
5. Tests de integración chequean que `/docs` responde 200 y que `/openapi.json` parsea.

### `ProblemDetails` schema

Definido una sola vez para reutilizar en todos los `responses`:

```rust
#[derive(Serialize, Deserialize, ToSchema)]
pub struct ProblemDetails {
    pub r#type: String,       // URI
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub instance: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_s: Option<u64>,
}
```
