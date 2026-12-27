# Spec 05 — Cache (Redis-protocol compatible)

## Backends soportados

El módulo [`src/cache/`](../../src/cache/) expone un façade `Cache` enum con dos variantes intercambiables al bootstrap:

| Variante | Cuándo se elige | Estado | Multi-instancia |
|---|---|---|---|
| `Cache::InMemory(InMemoryCache)` | `CACHE_IS_EXTERNAL=N` (default) o cuando la conexión a `RedisCache` falla en bootstrap (fallback con warning) | `Arc<RwLock<HashMap<String, Entry>>>` local al proceso + tarea de eviction periódica (`CACHE_MEMORY_CLEANUP_INTERVAL_SECS`, default 60s) | ❌ **NO compartido** — cada réplica mantiene su propio estado |
| `Cache::Redis(RedisCache)` | `CACHE_IS_EXTERNAL=Y` + `CACHE_URL` (o `CACHE_HOST` + composición de partes) resoluble | Servidor externo cualquiera que hable RESP (Redis Serialization Protocol) | ✓ **Compartido** entre todas las réplicas, y entre proceso productor (scheduler) y consumidor (handlers) |

### ⚠️ Aviso multi-instancia (`InMemoryCache`)

`InMemoryCache` vive en el heap de cada proceso. En despliegues de **≥2 réplicas detrás de un load balancer** — default productivo per [ADR 0008](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0008-infrastructure.md) (2 réplicas) + [ADR 0010](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0010-proxy-two-tier.md) (Traefik interno reparte requests) — el comportamiento DIVERGE entre réplicas:

| Operación | Consecuencia con `InMemoryCache` en multi-replica |
|---|---|
| `get` / `set_ex` (cache-aside) | Cada réplica calienta SU cache independientemente. Un request pega a la réplica A (miss → scrape), el siguiente request idéntico a la réplica B (otro miss → otro scrape). Sin deduplicación. |
| `del` (invalidación) | Local. Revocar una API key en réplica A no la invalida en B; tu usuario sigue pasando los rate-limits hasta el próximo restart o expiry. |
| `incr` (quota counter) | Local. Un contador `quota:{api_key_id}:d:{YYYYMMDD}` no es authoritative — cada réplica permite N requests, total real = N × replicas. |
| `set_nx` (distributed lock para `lock:fetch:{provider_id}`) | NO bloquea otras réplicas. Dos pueden scrapear el mismo provider simultáneamente, generar el mismo `source_hash` y desperdiciar el rate limit del upstream. |

**Regla operacional**:

- **Producción con ≥2 réplicas** → `CACHE_IS_EXTERNAL=Y` apuntando a un servidor compartido. Sin excepciones.
- **Single-replica de baja carga** → `InMemoryCache` aceptable si el costo de duplicar fetches es bajo y no hay quota counters críticos.
- **Dev local sin Docker** (`cargo run` directo) → `InMemoryCache` es el default natural.
- **Tests** → `InMemoryCache` salvo cuando se testea explícitamente el comportamiento del backend remoto (ver [`src/cache/redis.rs::integration_tests`](../../src/cache/redis.rs)).

El binario loguea `Cache backend ready: in-memory.` o `Cache backend ready: redis.` al startup — siempre verificar en el log de cada réplica.

### Backends Redis-protocol compatibles (drop-in para `CACHE_URL`)

`RedisCache` consume el crate `redis = "1"` que habla RESP. Cualquier servidor que implemente RESP es un drop-in: solo cambia `CACHE_URL`, no la app.

| Backend | Versión recomendada | Por qué adoptarlo | Notas para nuestro uso |
|---|---|---|---|
| **Redis** | 8.x (RSALv2 / SSPLv1 / AGPLv3) | Default productivo del bundled `docker-compose.yaml` (`redis:8-alpine`). Máxima compatibilidad con tutoriales y librerías. | Single-threaded; suficiente para nuestra escala MVP — un endpoint cacheado golpea Redis ~1 RTT. |
| **Valkey** | 7.x | Sustituto BSD-3 directo tras el cambio de licencia de Redis a RSALv2/SSPL ([fork de la Linux Foundation](https://valkey.io/)). | Protocolo idéntico, comandos sin diferencias materiales para nuestro uso (GET/SET/SET NX EX/EXPIRE/INCR/pipeline atómico). Recomendado para deployments donde la licencia importa. |
| **DragonflyDB** | 1.x | Hardware moderno con muchos cores + RAM: arquitectura shared-nothing, throughput superior a Redis single-thread cuando la carga es elevada. | Compatible con la mayoría del API Redis. Algunos comandos avanzados (`SUBSCRIBE` patterns, scripting Lua complejo) tienen sutilezas — irrelevante para nuestros patrones (cache-aside + counters + SET NX). |
| **KeyDB** | 6.x | Snapshot de Redis 6.2 con multithreading nativo; compatibilidad amplia para deployments single-node con alta carga. | Verificar el estado del proyecto antes de adoptar en producción crítica (la cadencia de releases ha disminuido tras la adquisición). |

#### Procedimiento de swap operacional

Cambiar de backend (ej. Redis → Valkey) NO requiere cambio de código, solo de configuración:

1. Levantar el nuevo backend en paralelo al actual (distintos puertos / hostnames).
2. Cambiar `CACHE_URL` (o `CACHE_HOST` / `CACHE_PORT` / `CACHE_PASSWORD_FILE`) en el `.env` / docker-compose / VPS de prod.
3. Rolling restart de las réplicas vía `docker-rollout` per [ADR 0008](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0008-infrastructure.md). Cada réplica conecta al nuevo backend en su próximo arranque.
4. La primera request a cada key recalienta el cache vía la cadena cache → DB → scrape — no hay migración de keys.
5. Decomisionar el backend viejo después de validar que las métricas (hit rate, latency) son equivalentes.

El cache es **regenerable desde la fuente autoritativa** (DB + scrape upstream), por eso el corte no requiere flush ni replicación de datos entre backends. Si necesitás warm-up (latency-sensitive), simplemente curl los endpoints más calientes después del switchover.

## Versión y librería runtime

- Crate `redis = "1"` con features `tokio-comp` + `connection-manager`. Funciona contra cualquiera de los backends listados arriba.
- Conexión vía `redis::aio::ConnectionManager` (auto-reconnect, multiplexing).
- `InMemoryCache` no requiere crate adicional — `tokio::sync::RwLock<HashMap>` + tarea de cleanup periódica (intervalo configurable vía `CACHE_MEMORY_CLEANUP_INTERVAL_SECS`).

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
