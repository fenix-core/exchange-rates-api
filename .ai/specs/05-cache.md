# Spec 05 — Cache (Redis)

## Versión y librería

- **Redis 7** (Docker `redis:7-alpine`).
- Crate `redis = { version = "0.27", features = ["tokio-comp", "connection-manager"] }`.
- Conexión vía `redis::aio::ConnectionManager` (auto-reconnect, multiplexing).

## Estrategia general

**Cache-Aside:**
1. Handler intenta `GET key` en Redis.
2. Hit → devuelve.
3. Miss → consulta DB → `SET key val EX ttl` → devuelve.

Para tasas vigentes, el TTL **no es fijo**: se calcula como `valid_until - now()` para que la cache invalide naturalmente al expirar la tasa.

## Convenciones de keys

| Patrón | Contenido | TTL |
|---|---|---|
| `rate:{provider_code}:{base}:{quote}:current` | JSON con tasa vigente | `valid_until - now()` (mín 30s) |
| `rate:{provider_code}:{base}:{quote}:{YYYY-MM-DD}` | Snapshot histórico de un día | 24h |
| `rate:{provider_code}:all:current` | JSON con todas las tasas vigentes del provider | `valid_until - now()` (mín 30s) |
| `quota:{api_key_id}:d:{YYYYMMDD}` | Contador requests del día | 26h (para overlap UTC) |
| `quota:{api_key_id}:m:{YYYYMM}` | Contador requests del mes | 32 días |
| `lock:fetch:{provider_id}` | SETNX para evitar fetches concurrentes | 5 min |
| `auth:key:{prefix}` | API key data (id, scopes, allowed_countries) | 60s |
| `auth:plan:{user_id}` | Plan limits para resolver quota fast | 60s |
| `webhook:retry:{delivery_id}` | Backoff state para reintento | hasta éxito o dead-letter |
| `holiday:{country_iso2}:{year}` | Set de fechas feriadas del año | 30 días |

## Patrones de invalidación

### Después de un fetch exitoso

```rust
let pipe = redis::pipe();
pipe.set_ex(format!("rate:{}:{}:{}:current", provider, base, quote), payload, ttl)
    .set_ex(format!("rate:{}:all:current", provider), all_payload, ttl)
    .del(format!("rate:{}:{}:{}:{}", provider, base, quote, today));
pipe.query_async(&mut conn).await?;
```

### Al revocar API key

```rust
// borra el cache para que el siguiente request falle 401
conn.del(format!("auth:key:{}", prefix)).await?;
```

### Al cambiar plan del usuario

```rust
conn.del(format!("auth:plan:{}", user_id)).await?;
```

## Locking distribuido (fetch idempotente)

Antes de scrapear un provider en el scheduler:

```rust
let lock_key = format!("lock:fetch:{}", provider_id);
let acquired: bool = conn.set_nx(&lock_key, hostname).await?;
if !acquired { return Ok(()); }       // otro nodo está scrapeando
conn.expire(&lock_key, 300).await?;   // safety release
let _guard = scopeguard::guard((), |_| {
    let _ = conn.del(&lock_key);      // best-effort
});
provider.fetch(&ctx).await?;
```

## Quota counter (incrementos atómicos)

```rust
let key = format!("quota:{}:d:{}", api_key_id, today_yyyymmdd());
let new_count: i64 = redis::pipe()
    .atomic()
    .incr(&key, 1)
    .expire(&key, 26 * 3600)  // sólo aplica si era nueva
    .ignore()
    .query_async(&mut conn).await?;

if new_count > daily_quota {
    return Err(AppError::QuotaExceeded { retry_after_s: seconds_until_midnight() });
}
```

Flush periódico (cron job interno cada 5 min) copia los buckets cerrados a `usage_counters` (PostgreSQL) y elimina las keys de Redis.

## Serialización

JSON con `serde_json` para legibilidad y debugging vía `redis-cli`. Para payloads grandes (>10KB), considerar `bincode` o compresión gzip — pero **no por defecto**.

## Patrón "stale-while-revalidate" (opcional Fase 6)

Devolver tasa cacheada incluso si está vencida, mientras se dispara fetch en background:

```rust
let cached: Option<CachedRate> = conn.get(&key).await?;
match cached {
    Some(c) if c.valid_until > now() => return Ok(c),
    Some(c) => {
        spawn_background_refresh(provider_id, currency);  // no await
        return Ok(c);                                      // devuelve stale
    }
    None => fetch_and_cache().await,
}
```

## Configuración

```rust
let client = redis::Client::open(cfg.redis_url.clone())?;
let conn = client.get_connection_manager().await?;
// ConnectionManager hace auto-reconnect y permite clones baratos
```

`AppState` guarda `ConnectionManager` (clonable, internamente `Arc`).

## Monitoreo

Métricas Prometheus a exponer (ver [12-observability.md](12-observability.md)):
- `cache_hits_total{key_pattern}`
- `cache_misses_total{key_pattern}`
- `cache_set_duration_seconds`
- `redis_connection_errors_total`
