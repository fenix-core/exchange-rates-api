# ADR 0004 — Estrategia de cache: TTL dinámico (`valid_until - now()`)

- **Status:** Aceptado
- **Fecha:** 2026-05-02

## Contexto

Vamos a cachear tasas en Redis para servir endpoints calientes (`GET /v1/{country}/{provider}/{currency}`) sin golpear Postgres en cada request.

Las opciones obvias son:
1. TTL fijo corto (60s, 5min, 1h).
2. TTL fijo largo + invalidación manual al persistir nueva tasa.
3. TTL dinámico calculado por entrada.

Las tasas tienen una característica especial: cada una sabe **hasta cuándo es válida** (`valid_until`). Por ejemplo, una tasa BCV publicada jueves 16:00 sabe que vale hasta lunes 07:59. Cachear esa entrada por sólo 60s desperdicia tanto Redis como Postgres (relectura innecesaria), y cachearla indefinidamente requiere invalidación manual confiable.

## Decisión

**TTL = `valid_until - now()`** para cada entrada cacheada de tasa vigente.

```rust
let ttl = (rate.valid_until.unwrap_or(now + Duration::hours(24)) - now)
    .max(Duration::seconds(30))     // mínimo 30s para evitar miss storms
    .min(Duration::days(7));        // máximo 7d como safety cap
let ttl_seconds = ttl.num_seconds() as u64;

conn.set_ex(
    format!("rate:{}:{}:{}:current", provider_code, base, quote),
    payload,
    ttl_seconds,
).await?;
```

Para tasas históricas (`rate:{provider}:{base}:{quote}:{YYYY-MM-DD}`) el TTL es 24h fijo (los datos del pasado no cambian).

Combinado con **invalidación explícita** cuando el scheduler persiste una nueva tasa: `DEL rate:{provider}:{base}:{quote}:current` para forzar relectura. Esto es defensivo — ya que el TTL natural debería expirar al mismo tiempo, pero por las dudas (corrección manual, import bulk).

## Alternativas consideradas

### TTL fijo corto (60s)

**Rechazado:** desperdicia recursos. Una tasa BCV es válida 3 días y la cache se renueva 4,320 veces para nada.

### TTL fijo largo (24h) + invalidación manual

**Rechazado:** funciona pero requiere cero bugs en el código de invalidación. Si una invalidación falla (Redis caído momentáneamente), la cache sirve datos viejos hasta 24h.

### Cache cero (siempre PG)

**Rechazado:** Postgres no escala a 5k req/s con queries complejas (left joins para cambio %).

### Cache + Redis pub/sub

Postgres LISTEN/NOTIFY o Redis pub/sub para invalidar. **Rechazado para Fase 1:** complejidad innecesaria. Considerar si crecemos a multi-región.

### Stale-while-revalidate (SWR)

Servir cache vencida mientras se refresca en background. **Diferido a Fase 6:** útil para resiliencia pero agrega complejidad. La estrategia base ya cubre los casos comunes.

## Consecuencias

### Positivas
- TTL natural — la entrada expira exactamente cuando deja de ser útil.
- Cero refrescos innecesarios.
- Si la cache se invalida implícitamente (TTL), no hay riesgo de inconsistencia.
- Combinado con invalidación explícita: doble seguridad.
- Min/max caps protegen contra edge cases (tasa con `valid_until = now` causaría TTL 0).

### Negativas
- TTL no es el mismo entre entradas — algunas viven 1min, otras 3 días. Difícil predecir tamaño de Redis (mitigado: las tasas son JSON pequeño, ~500 bytes c/u; 100 providers × 10 monedas = ~500KB total).
- Si `valid_until = NULL` (caso `next_publish=true`) hay que asumir un cap razonable (24h por defecto).
- Requiere recalcular `ttl` cada vez que se setea — mínimo overhead.

## Reglas operativas

1. Toda escritura de cache debe calcular el TTL dinámico, **no** usar un constant.
2. Mínimo TTL: 30s (evitar storms si la tasa expiró hace milisegundos).
3. Máximo TTL: 7 días (safety cap; sospechoso si una entrada vive más).
4. Al persistir una tasa nueva, hacer `DEL` de la key `:current` correspondiente como redundancia.
5. Para snapshots históricos (`:YYYY-MM-DD`), TTL fijo 24h (con `EXPIRE` no `EX`, ya que se setea una vez).
6. Métricas Prometheus tracking `cache_hits_total{key_pattern}` y `cache_misses_total{key_pattern}` para validar la estrategia.
