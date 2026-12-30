# Spec 09 — Autenticación (JWT + API Keys)

> **Stack HTTP:** Axum + Tower layers (ver [ADR 0005](../decisions/0005-framework-axum.md)).
>
> **Política:** auth construida self-hosted. Clerk, Auth0 y similares **excluidos** por [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md) (free tier limitado, paid pasado umbral). Aceptamos el costo de implementar JWT + argon2 a mano.

## Implementación (2026-10-09)

Primer corte en `src/auth/` (Fase 4). Diferencias con los snippets de abajo, deliberadas:

- `sub` del JWT = `users.uuid` (ADR 0006: los ids internos no salen de la API); se validan `iss` y el algoritmo (solo HS256). `UserAuth` relee el usuario en cada request: suspender/banear aplica al instante, no al expirar el token.
- Refresh tokens opacos (64 alfanuméricos, se guarda su SHA-256) con **rotación de un solo uso** por familia (`refresh_tokens.family_uuid`). Presentar uno ya rotado = robo → se revoca toda la familia. `logout` revoca la familia.
- API key: prefijo de 8 chars `[a-z2-7]`, secreto de 48 alfanuméricos (≈ 285 bits), sin dependencia de base32/base64. Límite de keys activas por usuario (`API_KEYS_MAX_PER_USER`).
- Login: un único 401 genérico y costo argon2 igual para emails inexistentes (hash dummy) — sin enumeración de cuentas. Cuenta no activa → 403.
- Sin proveedor de email aún: el registro crea usuarios `active` con `email_verified_at` NULL.
- Config: `JWT_SECRET` (≥ 32 bytes), `JWT_ACCESS_TTL_S`, `JWT_REFRESH_TTL_DAYS`, `API_KEY_ENV`, `API_KEYS_MAX_PER_USER`. Sin secreto o sin DB, `/auth/*` y `/me/*` no se montan.
- **Cambio de contraseña**: `PUT /me/password` pide la actual, cierra todas las sesiones y devuelve tokens nuevos para quien la cambia. Los access tokens ya emitidos valen hasta vencer (15 min) y las API keys no cambian. Comparte el límite por IP de `/auth/*`; una contraseña actual errónea es 400 (`invalid-current-password`), no 401.
- **Cuotas** (`auth::quota`, `auth::access`): `/v1/*` sigue abierto; con `X-Api-Key` la request cuenta contra buckets UTC día/mes en el cache — por **usuario** (override del usuario, si no la cuota del plan; sin límite durante el trial) y por **key** cuando tiene cap propio. Pasado el límite: 429 + `Retry-After`; con límite: `X-RateLimit-Limit|Remaining|Reset`. Key de otro país/provider → 403. Cache caído → fail-open.
- **Rate limit por IP** (`auth::rate_limit`): ventana fija de 1 min en el cache en vez de `tower_governor` (que guarda estado por proceso y no se comparte entre réplicas). `/v1` anónimo (`RATE_LIMIT_ANON_PER_MIN`, default off) y `/auth/*` (`RATE_LIMIT_AUTH_PER_MIN`, default 20). IP real: `X-Forwarded-For` a `TRUSTED_PROXY_HOPS` saltos desde la derecha (no falsificable por el cliente).
- **Límite de login por cuenta** (`auth::rate_limit::count_login`): `RATE_LIMIT_LOGIN_PER_ACCOUNT` intentos fallidos (default 20) por ventana fija de 15 min, desde cualquier IP. Se cuenta antes de verificar la contraseña, así que los intentos en paralelo no lo pasan; entrar bien borra el contador. Pasado el límite: 429 + `Retry-After` aunque la contraseña sea correcta, y también para emails inexistentes (sin enumeración). Una IP desde la que la cuenta entró en los últimos 30 días lleva su propio contador: atacar la cuenta no bloquea al dueño en su red habitual. Cache caído → fail-open.
- **Historial de uso**: `usage_counters` por key y bucket, con deltas acumulados en memoria y volcados cada 30 s (UPSERT aditivo, seguro con réplicas); también actualiza `api_keys.last_used_at`.
- **RBAC del panel admin** (`src/admin/access.rs`, migración `20261009030000_admin_rbac.sql`): `users ─< user_roles >─ roles ─< role_permissions >─ permissions`, desacoplado de `users.role` (rol de negocio). Cada ruta `/admin/*` exige un permiso (`ROUTE_PERMISSIONS`, por ruta + método; una ruta no clasificada queda cerrada). Credenciales: el access token de un usuario con roles de staff (permisos cacheados 60 s, invalidados al cambiar roles/estado) o `ADMIN_API_TOKEN` como break-glass con todos los permisos (así se asigna el primer `super_admin`). `roles:assign` (asignar roles) solo lo tiene `super_admin` de fábrica; dar o quitar `super_admin`, o cambiar el estado de una cuenta que lo tiene, exige además actuar con ese rol; los demás solo asignan roles que no otorguen nada que su rol activo no tenga (403), aunque sí pueden conservar o quitar los que la cuenta ya tenía; nadie de staff cambia su propio estado, y sus roles solo quien actúa como `super_admin`, que no puede quitarse ese rol. `POST /admin/users` (`users:create`) crea cuentas con las reglas de `/auth/register`, activas y sin roles de staff; quien las crea define la contraseña inicial. Cookies `__Host-` httpOnly para el panel quedan para cuando exista el frontend (Bearer por ahora).
- **Rol activo y predeterminado** (2026-12-28, migración `20261228000000_users_default_role.sql`): un usuario puede tener varios roles de staff, pero cada request usa **solo los permisos de uno**. Es el de la cabecera `X-Staff-Role` si está asignado (si no, 403, nunca otro rol en silencio) o, sin cabecera, el predeterminado (`users.default_roles_id`). La clave foránea hacia `user_roles` impide un predeterminado no asignado y lo limpia al quitar el rol; sin valor, cuenta el primer rol asignado. Se elige con `default_role` en `PUT /admin/users/{id}/staff-roles`; cada quien elige el suyo, entre los que ya tiene, con `PUT /admin/me/default-role`; `GET /admin/me` devuelve `roles`, `active_role`, `default_role` y los permisos del activo.
- **Permisos editables**: `PUT /admin/roles/{code}/permissions` reemplaza lo que otorga un rol (al menos un permiso, del catálogo `GET /admin/permissions`) e invalida el cache de quienes lo tienen. Exige `roles:permissions` y, salvo a `super_admin`, solo deja añadir permisos que otorga el rol activo de quien edita (403); conservar los que el rol ya tenía o quitarlos sí se puede. A `super_admin` solo lo modifica quien actúa con ese rol (o el token break-glass), y siempre conserva `users:read`, `roles:read`, `roles:assign` y `roles:permissions`, para que pueda recuperar el resto.
- **Roles propios** (migración `20261231000000_manage_roles.sql`): `POST /admin/roles` (`roles:create`) crea un rol con nombre único sin distinguir mayúsculas y al menos un permiso, con el mismo límite que al editarlos: solo los que tiene quien lo crea. El `code` sale del nombre y no cambia nunca, porque lo usan `X-Staff-Role` y las asignaciones. `PUT /admin/roles/{code}` (`roles:update`) cambia nombre y descripción; `DELETE` (`roles:delete`) responde 409 mientras lo tenga alguna cuenta no eliminada. Los cinco de fábrica (`is_system`) no se renombran ni se eliminan (403). De fábrica, los tres permisos son solo de `super_admin`.
- **Un permiso por acción** (2026-12-29, migración `20261229000000_granular_permissions.sql`): 25 permisos; la tabla `ROUTE_PERMISSIONS` de `src/admin/access.rs` es la lista completa, y un test comprueba que cada uno abre solo sus rutas y que el catálogo no ofrece ninguno sin uso. Eliminar una cuenta exige `users:delete` además de `users:status`, porque comparten ruta. `users:write` y `roles:write`, a los que reemplazan, se borraron en el release siguiente (`20261230000000_drop_retired_permissions.sql`). `scheduler:operate` y `audit:read` están inactivos porque no protegían ninguna ruta; los reactiva la migración que traiga su primer endpoint.
- Pendiente: verificación de email y recuperación de contraseña (bloqueadas por el proveedor de email).

## Dos esquemas paralelos

| Esquema | Para | Header |
|---|---|---|
| **JWT** | Endpoints `/me/*` y `/admin/*` (login web/dashboard) | `Authorization: Bearer <token>` |
| **API Key** | Endpoints `/v1/*` (uso programático) | `X-Api-Key: <prefix>_<secret>` |
| **Plugin Token** | Endpoints `/v1/*` desde plugins | `X-Plugin-Token: <token>` |

## Crates

```toml
jsonwebtoken = { version = "12", features = ["aws_lc_rs"] }
argon2 = "0.6"
rand = "0.10"
sha2 = "0.10"
hex = "0.4"
uuid = { version = "1", features = ["v4"] }
```

## JWT

### Estructura

```rust
#[derive(Serialize, Deserialize)]
pub struct Claims {
    pub sub: i64,            // user_id
    pub role: UserRole,
    pub exp: usize,          // expiration unix
    pub iat: usize,
    pub jti: String,         // ID único (para revocación opcional)
}
```

### Configuración

- Algoritmo: **HS256** (suficiente para single-issuer).
- Secret: `JWT_SECRET` env (mín 32 bytes).
- Access token TTL: **15 minutos**.
- Refresh token TTL: **30 días**, almacenado en tabla `refresh_tokens(id, user_id, token_hash, expires_at, revoked_at)`.

### Flujo

1. `POST /auth/login` con email/password → valida con argon2 → retorna `{access, refresh}`.
2. Cliente guarda ambos.
3. Cliente envía access en `Authorization: Bearer ...`.
4. Cuando expira → `POST /auth/refresh {refresh_token}` → retorna nuevo par.
5. `POST /auth/logout` → revoca el refresh token.

### Generación

```rust
pub fn issue_access(user: &User, secret: &[u8]) -> Result<String> {
    let exp = (Utc::now() + Duration::minutes(15)).timestamp() as usize;
    let claims = Claims {
        sub: user.id, role: user.role, exp,
        iat: Utc::now().timestamp() as usize,
        jti: Uuid::new_v4().to_string(),
    };
    encode(&Header::default(), &claims, &EncodingKey::from_secret(secret))
        .map_err(Into::into)
}
```

## Hash de password

```rust
use argon2::{Argon2, PasswordHasher, PasswordVerifier, password_hash::{SaltString, PasswordHash}};

pub fn hash_password(plain: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(plain.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow!(e))
}

pub fn verify_password(plain: &str, hash: &str) -> Result<bool> {
    let parsed = PasswordHash::new(hash).map_err(|e| anyhow!(e))?;
    Ok(Argon2::default().verify_password(plain.as_bytes(), &parsed).is_ok())
}
```

Argon2id con parámetros default (m=19MB, t=2, p=1) es OWASP-compliant para 2026.

## API Keys

### Formato visible al usuario

```
xrk_live_abc12345_kFp93XmZqL...
└┬─┘ └┬──┘ └────┬───┘ └────────┬─────────┘
prod env  prefix(8)        secret(48 b64)
```

- `xrk_` = nuestro prefijo de marca (eXchange Rates Key).
- `live` o `test`.
- `prefix` = 8 chars alphanumeric, almacenado en `api_keys.prefix`, indexado, **visible** al usuario en UI.
- `secret` = 48 bytes random base64-urlsafe, **NO se almacena** — solo su hash.

### Generación

```rust
use rand::{rngs::OsRng, RngCore};

pub fn generate_api_key(env: &str) -> (String, String, String) {
    let mut prefix_bytes = [0u8; 6];
    let mut secret_bytes = [0u8; 36];
    OsRng.fill_bytes(&mut prefix_bytes);
    OsRng.fill_bytes(&mut secret_bytes);

    let prefix = base32::encode(base32::Alphabet::Rfc4648 { padding: false }, &prefix_bytes)
        .to_lowercase()
        .chars().take(8).collect::<String>();
    let secret = URL_SAFE_NO_PAD.encode(&secret_bytes);

    let full = format!("xrk_{env}_{prefix}_{secret}");
    let hash = sha256_hex(&secret);

    (full, prefix, hash)
}

fn sha256_hex(s: &str) -> String {
    use sha2::{Sha256, Digest};
    hex::encode(Sha256::digest(s.as_bytes()))
}
```

**Importante:** mostrar la key completa **una sola vez** al crearla, nunca más.

### Lookup en request

```rust
pub async fn validate_api_key(state: &AppState, header: &str) -> Result<ApiKeyContext, AppError> {
    let parts: Vec<&str> = header.split('_').collect();
    if parts.len() != 4 || parts[0] != "xrk" { return Err(AppError::Unauthorized); }
    let prefix = parts[2];
    let secret = parts[3];

    // Cache primero (60s TTL)
    if let Some(ctx) = cache_lookup(&state.redis, prefix).await? {
        if verify_secret(&ctx.key_hash, secret) { return Ok(ctx); }
    }

    // DB
    let row = api_keys_repo::find_by_prefix(&state.db, prefix).await?
        .ok_or(AppError::Unauthorized)?;
    if row.revoked_at.is_some() { return Err(AppError::Unauthorized); }
    if !verify_secret(&row.key_hash, secret) { return Err(AppError::Unauthorized); }
    if row.expires_at.map_or(false, |e| e < Utc::now()) { return Err(AppError::Unauthorized); }

    let ctx = ApiKeyContext::from(row);
    cache_store(&state.redis, prefix, &ctx, 60).await?;
    Ok(ctx)
}

fn verify_secret(stored_hash: &str, provided_secret: &str) -> bool {
    use subtle::ConstantTimeEq;
    let computed = sha256_hex(provided_secret);
    computed.as_bytes().ct_eq(stored_hash.as_bytes()).into()
}
```

### `ApiKeyContext`

```rust
pub struct ApiKeyContext {
    pub api_key_id: i64,
    pub user_id: i64,
    pub plan: PlanLimits,
    pub scopes: Vec<String>,
    pub allowed_providers: Option<Vec<String>>,    // None = sin restricción
    pub allowed_countries: Option<Vec<String>>,
}
```

## Extractors y middleware (Axum + Tower)

En Axum, los conceptos de "middleware" y "extractor" se combinan: un extractor que falla cortocircuita el request con error. Los layers (Tower) son para procesamiento transversal (logging, request_id, compression).

### `UserAuth` extractor (JWT)

```rust
use axum::{
    async_trait,
    extract::{FromRequestParts, State},
    http::{request::Parts, StatusCode},
    RequestPartsExt,
};
use axum_extra::{
    headers::{authorization::Bearer, Authorization},
    TypedHeader,
};

pub struct UserAuth {
    pub user_id: i64,
    pub role: UserRole,
}

#[async_trait]
impl FromRequestParts<AppState> for UserAuth {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let TypedHeader(Authorization(bearer)) = parts
            .extract::<TypedHeader<Authorization<Bearer>>>()
            .await
            .map_err(|_| AppError::Unauthorized)?;

        let claims = jwt::decode_access(bearer.token(), &state.cfg.jwt_secret)
            .map_err(|_| AppError::Unauthorized)?;

        Ok(UserAuth { user_id: claims.sub, role: claims.role })
    }
}

// Uso en handler:
async fn me(auth: UserAuth, State(state): State<AppState>) -> Result<Json<MeResponse>, AppError> {
    let user = users_repo::find(&state.db, auth.user_id).await?;
    Ok(Json(MeResponse::from(user)))
}
```

### `AuthApiKey` extractor

```rust
pub struct AuthApiKey(pub ApiKeyContext);

#[async_trait]
impl FromRequestParts<AppState> for AuthApiKey {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let header = parts.headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .ok_or(AppError::Unauthorized)?;

        let ctx = api_key_service::validate(state, header).await?;
        Ok(AuthApiKey(ctx))
    }
}
```

### `QuotaGuard` (middleware function)

Aplicado como layer encadenado **después** de extraer `AuthApiKey`. Lee plan desde context, INCR Redis, devuelve 429 si excede:

```rust
use axum::{extract::State, middleware::Next, response::Response, http::Request};

pub async fn quota_guard<B>(
    State(state): State<AppState>,
    AuthApiKey(ctx): AuthApiKey,
    req: Request<B>,
    next: Next<B>,
) -> Result<Response, AppError> {
    let mut redis = state.redis.clone();
    quota::check_and_increment(&mut redis, &ctx).await?;
    Ok(next.run(req).await)
}

// Aplicado en router:
Router::new()
    .route("/v1/{country}/{provider}/{currency}", get(get_rate))
    .layer(middleware::from_fn_with_state(state.clone(), quota_guard))
```

### `CountryScopeGuard`

Validación inline en el handler usando el `ApiKeyContext` ya extraído:

```rust
fn ensure_country_allowed(ctx: &ApiKeyContext, country: &str) -> Result<(), AppError> {
    if let Some(allowed) = &ctx.allowed_countries {
        if !allowed.contains(&country.to_uppercase()) {
            return Err(AppError::Forbidden(
                format!("API key sin permiso para país {country}")
            ));
        }
    }
    Ok(())
}

async fn get_rate(
    State(state): State<AppState>,
    Path((country, provider, currency)): Path<(String, String, String)>,
    AuthApiKey(ctx): AuthApiKey,
) -> Result<Json<RateResponse>, AppError> {
    ensure_country_allowed(&ctx, &country)?;
    // ...
}
```

Alternativa: extractor compuesto `AuthApiKeyForCountry(country)` que combine ambos pasos.

## Scopes

| Scope | Permite |
|---|---|
| `read` | GET /v1/* (default) |
| `read:history` | GET /v1/.../history |
| `convert` | POST /v1/convert |
| `import:write` | POST /admin/.../import |
| `webhooks:manage` | CRUD /me/webhooks |

## Revocación

`DELETE /me/keys/{id}` setea `revoked_at = now()` y elimina la key del cache Redis (`auth:key:{prefix}`). Próxima request con esa key → 401 inmediato.

## Plugin tokens

Esquema separado en tabla `plugin_keys`. El header es `X-Plugin-Token`. La validación:

1. Lookup directo en `plugin_keys.purchase_token` (con cache 60s).
2. Si activo (no `revoked_at`) → asociar a la `api_key_id` interna.
3. Aplicar scopes restringidos (`allowed_endpoints` ⊂ {`rate_current`, `widget`}).
4. Sin quota individual — el plan está atado al producto del marketplace.

## Auditoría

Log estructurado por cada autenticación:

```rust
tracing::info!(
    target: "auth",
    user_id = ctx.user_id,
    api_key_id = ctx.api_key_id,
    method = "api_key",
    ip = %client_ip,
    "auth ok"
);
```

Para `/admin/*`, log a tabla `audit_log` (Fase 6) además del tracing.
