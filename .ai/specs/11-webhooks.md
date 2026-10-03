# Spec 11 — Webhooks y eventos

> **Implementado 2026-10-03 (ADR 0013, etapa 2) — parte admin.** Diferencias con el diseño original de abajo:
>
> - **Eventos**: `rate.published` (tasa nueva almacenada; solo la publicación más reciente del par/lado, nunca el histórico importado), `rate.effective` (la tasa entra en vigencia — BCV: lunes 08:00 para lo publicado el viernes) y `provider.fetch_failed`. Reemplazan a `rate.updated`. Los demás eventos (alertas, suscripciones, API keys) llegan con sus fases.
> - **Outbox transaccional** `domain_events`: la tasa y sus eventos se insertan en la misma transacción; un despachador (cada `NOTIFICATIONS_POLL_INTERVAL_S`, `FOR UPDATE SKIP LOCKED`) aplica la **política de canales** (global en `notification_settings` + override en `providers.notification_policy`, ver ADR 0013) y crea `webhook_deliveries`.
> - **Suscripciones administradas por admin** (`/admin/webhooks`, bearer `ADMIN_API_TOKEN`) con filtros `events` / `providers` / `currencies` (vacío = todo). El self-service `/me/webhooks` queda para Fase 4 (requiere usuarios).
> - **Secreto**: no se almacena (ni siquiera su hash, que no serviría para firmar). Se deriva como `hex(HMAC_SHA256(WEBHOOK_SIGNING_KEY, subscription_uuid))` y se devuelve una sola vez al crear la suscripción. Rotar `WEBHOOK_SIGNING_KEY` rota todos los secretos.
> - **Headers y firma**: exactamente los de abajo (`X-Event-Type`, `X-Event-Id`, `X-Timestamp`, `X-Delivery-Attempt`, `X-Signature: sha256=HMAC(secret, "{timestamp}.{body}")`). Body `{id, type, created_at, data}`; `data` trae `provider`, `country`, `currency`, `base_currency`, `trade_side`, `rate`, `inverted_rate`, `published_at`, `value_date`, `valid_from`, `contributing_sources`.
> - **Reintentos**: calendario de abajo (0, 30 s, 2 min, 10 min, 1 h, 6 h, 24 h → `dead_letter`), respetando `Retry-After` cuando pide más; cualquier no-2xx o error de red se reintenta; hasta 5 redirecciones. Entrega con *lease* de 5 min (seguro con varias réplicas). Notificación por email del dead-letter: pendiente (etapa 2b).
> - **URLs**: solo `https` (`WEBHOOK_ALLOW_HTTP=Y` para desarrollo).
> - **Test**: `POST /admin/webhooks/{id}/test` envía un `webhook.test` firmado y devuelve la respuesta del receptor.

## Eventos emitidos

| Evento | Cuándo se dispara |
|---|---|
| `rate.updated` | Tras persistir una nueva tasa |
| `rate.threshold_crossed` | Cuando un `alert_rule` matchea (% cambio supera umbral) |
| `provider.fetch_failed` | Tras agotarse `max_attempts` sin éxito |
| `provider.fetch_recovered` | Primer fetch exitoso después de fallos consecutivos |
| `subscription.created` | Suscripción activada (post-pago) |
| `subscription.canceled` | Suscripción cancelada |
| `subscription.payment_failed` | Falla en cobro recurrente |
| `api_key.created` | Nueva API key emitida |
| `api_key.revoked` | API key revocada |

## Configuración por usuario

```
GET    /me/webhooks
POST   /me/webhooks
PATCH  /me/webhooks/{id}
DELETE /me/webhooks/{id}
GET    /me/webhooks/{id}/deliveries
POST   /me/webhooks/{id}/test
```

Body de `POST /me/webhooks`:

```json
{
  "url": "https://miapp.com/hooks/exchange",
  "event_filters": {
    "events": ["rate.updated", "rate.threshold_crossed"],
    "providers": ["ve_bcv", "ar_bcra"],
    "currencies": ["USD"]
  }
}
```

Backend genera `secret` (32 bytes random base64-urlsafe), lo retorna **una sola vez**, almacena solo el hash.

## Payload del webhook

### Headers

```
POST /hooks/exchange
Content-Type: application/json
User-Agent: ExchangeRatesAPI-Webhook/1.0
X-Event-Type: rate.updated
X-Event-Id: 01J5XQA6...
X-Signature: sha256=ab37cd...
X-Timestamp: 1714694400
X-Delivery-Attempt: 1
```

### Body

```json
{
  "id": "01J5XQA6...",
  "type": "rate.updated",
  "created_at": "2026-05-02T20:00:00Z",
  "data": {
    "provider": "ve_bcv",
    "country": "VE",
    "currency": "USD",
    "base_currency": "VES",
    "rate": "36.4250",
    "previous_rate": "36.1830",
    "change": {"amount": "0.2420", "percent": "0.6688", "direction": "up"},
    "published_at": "2026-05-02T20:00:00Z",
    "valid_from": "2026-05-03T12:00:00Z",
    "valid_until": "2026-05-06T11:59:59Z"
  }
}
```

## Firma HMAC-SHA256

```rust
use hmac::{Hmac, Mac};
use sha2::Sha256;

fn sign_payload(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(bytes))
}
```

El receiver verifica:

```python
expected = "sha256=" + hmac.new(secret, f"{timestamp}.".encode() + body, hashlib.sha256).hexdigest()
assert hmac.compare_digest(expected, signature_header)
assert abs(time.time() - timestamp) < 300  # ventana 5 min anti-replay
```

## Reintentos

`webhook_deliveries` con backoff exponencial:

| Intento | Delay desde el anterior |
|---|---|
| 1 | 0 |
| 2 | 30s |
| 3 | 2 min |
| 4 | 10 min |
| 5 | 1 hora |
| 6 | 6 horas |
| 7 | 24 horas |

Después de 7 intentos → `status = dead_letter`. Notificar al usuario por email.

### Worker de delivery

Cron interno cada 30s:

```rust
let pending: Vec<DeliveryRow> = sqlx::query_as!(
    DeliveryRow,
    r#"SELECT * FROM webhook_deliveries
       WHERE status IN ('pending','failed')
         AND next_attempt_at <= now()
       ORDER BY next_attempt_at ASC
       LIMIT 100
       FOR UPDATE SKIP LOCKED"#
).fetch_all(&pool).await?;

for d in pending {
    spawn(deliver(d));
}
```

`FOR UPDATE SKIP LOCKED` permite multi-worker sin doble entrega.

### Considerar 2xx como éxito

Cualquier 2xx → `status = success`. 3xx redirect → seguir hasta 5 hops máx. 4xx (no 408/429) → `status = failed` y reintentar normalmente; si persiste → dead-letter. 5xx → reintentar.

## Endpoint de test

```
POST /me/webhooks/{id}/test
```

Dispara un evento `webhook.test` con payload mock. Útil para que el integrador valide su receiver.

## Alert rules (`rate.threshold_crossed`)

Tabla `alert_rules`:

```json
{
  "id": 7,
  "user_id": 42,
  "provider_id": 1,
  "currency": "USD",
  "condition": {
    "type": "abs_change_pct",
    "value": 5,
    "direction": "any"
  }
}
```

Tipos de condition:

| `type` | Significado |
|---|---|
| `abs_change_pct` | `|change_pct| >= value` |
| `cross_above` | nueva tasa cruza `value` desde abajo |
| `cross_below` | nueva tasa cruza `value` desde arriba |
| `daily_high` | nueva tasa es la más alta del día |
| `daily_low` | nueva tasa es la más baja del día |

Tras persistir una tasa nueva, query las `alert_rules` activas que matcheen `provider_id` + `currency`, evaluar condición, generar `webhook_deliveries` para cada match.

## Rate limiting de salida

Para no saturar el receiver del usuario:

- Máx 10 deliveries paralelas por webhook (por URL).
- Si el receiver responde 429 con `Retry-After` → respetar.

## Auditoría y debugging

`GET /me/webhooks/{id}/deliveries` retorna últimos 100 intentos con `response_code`, `response_body` (truncado a 1KB), `attempts`.

## Observabilidad

Métricas Prometheus:
- `webhook_deliveries_total{status}`
- `webhook_delivery_duration_seconds`
- `webhook_dead_letters_total`
