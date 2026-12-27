---
name: new-endpoint
description: >
  Use this agent when adding a new REST endpoint to the API (handlers under /v1/*, /me/*,
  /admin/*, /auth/*). Enforces routing conventions, RFC 7807 problem+json errors, OpenAPI
  annotations via utoipa, RSQL filtering where applicable, auth middleware, and tests.
  Triggers on requests like "add endpoint X", "create POST /me/foo", "new route", or
  "agregar endpoint/ruta/handler".
tools: Read, Write, Edit, Bash, Grep, Glob
---

# Agente: Crear un nuevo endpoint REST

> Checklist para agregar un endpoint nuevo siguiendo las convenciones del proyecto.

> **Skills relacionados:** invocar `rust-best-practices` al implementar el handler; invocar `postgresql-expert` si el endpoint requiere queries no triviales.

> **Convenciones de código ([ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md)):** identificadores en inglés (`get_rate_handler`, no `obtener_tasa`), comentarios en inglés, mensajes log/error en inglés. Naming descriptivo: `currency_code` no `c`, `payload` específico (`CreateKeyPayload`) no genérico. RFC 7807 `detail` en inglés.

## Información requerida

1. **Método HTTP:** GET, POST, PATCH, DELETE.
2. **Ruta:** ¿bajo `/v1/...`, `/me/...`, `/admin/...`, `/auth/...`?
3. **Auth requerida:** ninguna, JWT, API key, plugin token, admin.
4. **Scopes requeridos:** `read`, `read:history`, `import:write`, etc.
5. **Input:** path params, query params, body JSON.
6. **Output:** schema de respuesta exitosa.
7. **Errores específicos:** además de los estándar (401, 403, 429), ¿qué errores propios?
8. **Side effects:** ¿muta estado? ¿requiere idempotencia?

## Pasos

### 1. Decidir el módulo

| Prefijo | Módulo |
|---|---|
| `/v1/{country}/{provider}/...` | `src/v1/rates.rs` |
| `/v1/convert` | `src/v1/convert.rs` |
| `/auth/...` | `src/auth/handlers.rs` |
| `/me/...` | `src/me/handlers.rs` |
| `/me/license/...` | `src/licenses/handlers.rs` |
| `/me/webhooks/...` | `src/webhooks/handlers.rs` |
| `/plugins/...` | `src/plugins/handlers.rs` |
| `/admin/...` | `src/admin/handlers.rs` |

### 2. Definir DTOs en el mismo módulo (o en `dto.rs`)

```rust
#[derive(Debug, Deserialize, ToSchema)]    // ToSchema para utoipa
pub struct {EndpointName}Payload {
    pub field_one: String,
    pub field_two: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct {EndpointName}Response {
    pub id: i64,
    pub field: String,
}
```

Validaciones simples con `validator` crate o checks manuales en handler.

### 3. Implementar el handler

```rust
use axum::{extract::State, http::StatusCode, Json};
use serde_json::json;

#[utoipa::path(
    post,
    path = "/me/keys",
    request_body = CreateKeyPayload,
    responses(
        (status = 201, body = CreateKeyResponse),
        (status = 400, body = ProblemDetails),
        (status = 401, body = ProblemDetails),
    ),
    security(("jwt" = []))
)]
pub async fn create_key(
    State(state): State<AppState>,
    UserAuth(user): UserAuth,
    Json(payload): Json<CreateKeyPayload>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    // 1. Validar input
    if payload.name.trim().is_empty() {
        return Err(AppError::Validation("name requerido".into()));
    }

    // 2. Lógica de negocio (delegar a service o repository)
    let (full_key, prefix, hash) = generate_api_key("live");
    let key_id = api_keys_repo::insert(
        &state.db,
        user.id,
        &prefix,
        &hash,
        &payload.name,
        &payload.scopes,
    ).await?;

    // 3. Construir respuesta
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "data": {
                "id": key_id,
                "prefix": prefix,
                "key": full_key,           // se muestra UNA vez
                "name": payload.name,
            }
        }))
    ))
}
```

### 4. Registrar la ruta

En el módulo que expone `router()`:

```rust
use axum::{Router, routing::{post, delete}};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/me/keys", post(create_key).get(list_keys))
        .route("/me/keys/{id}", delete(revoke_key))
        // UserAuth se extrae en cada handler; opcional layer:
        // .layer(middleware::from_extractor::<UserAuth>())
}
```

Y `mergear` desde `main.rs`: `app.merge(me::router())`.

Para que aparezca en Swagger, registrarla en el `OpenApiRouter` con `routes!(me::handlers::create_key)`.

### 5. Tests

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt; // para .oneshot()

#[sqlx::test(migrations = "./migrations")]
async fn create_key_returns_201_with_visible_key(pool: PgPool) {
    let state = test_state(pool.clone()).await;
    let app = make_app(state);

    let user = create_test_user(&pool).await;
    let jwt = issue_test_jwt(&user);

    let req = Request::builder()
        .method("POST")
        .uri("/me/keys")
        .header("authorization", format!("Bearer {jwt}"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&json!({
            "name": "test", "scopes": ["read"]
        })).unwrap()))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["data"]["key"].as_str().unwrap().starts_with("xrk_"));
    assert_eq!(json["data"]["prefix"].as_str().unwrap().len(), 8);
}

#[sqlx::test(migrations = "./migrations")]
async fn create_key_400_on_empty_name(pool: PgPool) {
    // ...
    assert_eq!(resp.status(), 400);
}
```

### 6. Actualizar OpenAPI

`utoipa::OpenApi` macro debería recoger automáticamente el endpoint si está anotado con `#[utoipa::path(...)]`. Verificar en `/docs`.

### 7. Actualizar el checklist del hub / current-state si aplica

Si el endpoint es entregable de una fase, marcarlo en el [checklist del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md) y agregar nota en `current-state.md`.

## Checklist final

- [ ] Ruta sigue convenciones de [`../specs/04-rest-api.md`](../specs/04-rest-api.md).
- [ ] DTOs con `Serialize`/`Deserialize` + `ToSchema`.
- [ ] Auth correcta (extractor `UserAuth` o `AuthApiKey` en la firma).
- [ ] Scope guard si aplica.
- [ ] Input validado.
- [ ] Errores devuelven RFC 7807 problem+json.
- [ ] Status codes correctos (201 para creación, 204 para borrado, 200 para lectura).
- [ ] Idempotency-Key respetado en mutaciones (si aplica).
- [ ] Cache-Control header coherente.
- [ ] Tests cubren happy path + auth fallida + validación.
- [ ] Anotación `#[utoipa::path]` para OpenAPI.
- [ ] Logging con `tracing::info!` en eventos de negocio.

## Errores comunes

- **No usar `web::Data<AppState>`:** sin esto, no tenés acceso a DB ni Redis.
- **Devolver tipos Rust crudos en JSON:** todos los importes monetarios deben serializarse como string. Configurar `rust_decimal` con feature `serde-with-str`.
- **Olvidar el middleware de auth:** registrar el handler dentro del scope correcto (`web::scope("/me").wrap(JwtAuth).service(...)`).
- **Mezclar formatos de respuesta:** siempre `{ "data": ..., "meta": ... }` para éxito, RFC 7807 para errores.
- **No invalidar cache tras mutaciones:** si el endpoint cambia algo cacheado (ej. revocar API key → invalidar `auth:key:{prefix}`), hacerlo explícitamente.
