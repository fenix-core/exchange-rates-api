# Spec 10 — Billing, Planes, Cuotas y Licencias

## Modelo de planes

| Plan | Precio | Daily Quota | Monthly Quota | Países | Subkeys | Webhooks |
|---|---|---|---|---|---|---|
| **Free** | USD 0 | 100 | 1,000 | 1 a elegir | 0 | 0 |
| **Pro** | USD 15/mes | ilimitado fair-use | ilimitado | hasta 5 (precio adicional por país extra) | 0 | 5 |
| **Developer** | USD 99/mes | ilimitado | ilimitado | scope geográfico configurable | 50 | 20 |
| **Enterprise** | USD 499+/mes | ilimitado | ilimitado | global | ilimitado | ilimitado |

Precios sugeridos (sujetos a validación — ver los riesgos del [roadmap](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md)). Configurables vía tabla `plans`.

## Quota enforcement (middleware `QuotaGuard`)

### Flujo por request

```rust
async fn quota_guard(ctx: &ApiKeyContext, redis: &mut ConnectionManager) -> Result<(), AppError> {
    let limits = &ctx.plan;

    // Daily
    if let Some(daily_limit) = limits.daily_quota {
        let key = format!("quota:{}:d:{}", ctx.api_key_id, today_yyyymmdd());
        let count: i64 = redis::pipe()
            .atomic()
            .incr(&key, 1)
            .expire(&key, 26 * 3600)
            .ignore()
            .query_async(redis).await?;

        if count > daily_limit {
            return Err(AppError::QuotaExceeded {
                retry_after_s: seconds_until_midnight(),
            });
        }
    }

    // Monthly
    if let Some(monthly_limit) = limits.monthly_quota {
        let key = format!("quota:{}:m:{}", ctx.api_key_id, current_yyyymm());
        let count: i64 = redis::pipe()
            .atomic()
            .incr(&key, 1)
            .expire(&key, 32 * 24 * 3600)
            .ignore()
            .query_async(redis).await?;

        if count > monthly_limit {
            return Err(AppError::QuotaExceeded {
                retry_after_s: seconds_until_next_month(),
            });
        }
    }

    Ok(())
}
```

Headers de respuesta cuando se atraviesa el guard:

```
X-RateLimit-Limit-Day: 1000
X-RateLimit-Remaining-Day: 487
X-RateLimit-Reset-Day: 1714694400
X-RateLimit-Limit-Month: 30000
X-RateLimit-Remaining-Month: 12450
```

### Flush periódico a `usage_counters`

Job cada 5 min recorre las keys cerradas de Redis y persiste en PostgreSQL (para reportes y compliance). Sólo agregados, no por-request.

## Pagos

### Procesadores

> **Política ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)):** los procesadores siguientes son **fee-transaccional** (sin suscripción ni trial). Solo cobran un % sobre transacciones recibidas — cero costo si no hay ingresos. Por eso están permitidos a pesar de no ser OSS.

- **Stripe**: USD/EUR globales fuera de VE. Fee típico ~2.9% + USD 0.30/cobro. Sin cuota mensual.
- **MercadoPago**: LATAM, incluye VE en algunos casos. Fee variable por país (~3-5%). Sin cuota mensual.
- **BinancePay** o cripto USDT: para usuarios VE sin acceso a banca tradicional. Fees mínimos. Sin cuota mensual.

### Flujo Stripe

1. `POST /me/subscription/checkout {plan_code: "pro"}` → backend crea Checkout Session con metadata `{user_id, plan_id}` → devuelve `url`.
2. Usuario paga en Stripe.
3. Stripe envía webhook a `POST /webhooks/stripe`:
   - `checkout.session.completed` → crear `subscriptions` row, set `status=active`, copiar `payment_provider_ref`.
   - `invoice.payment_failed` → set `status=past_due`.
   - `customer.subscription.deleted` → set `status=canceled`.
4. Cron diario: revisa `subscriptions.status=past_due` → grace period 3 días → downgrade a Free.

### Flujo MercadoPago

Similar al de Stripe. El crate `mercadopago-rs` (o cliente custom con `reqwest`) maneja la API. Webhooks llegan a `POST /webhooks/mercadopago`.

### Idempotencia

Todo handler de webhook valida firma + chequea `event_id` contra tabla `payment_webhook_events` para no procesar duplicados.

## Developer License

Un usuario con plan **Developer** obtiene:

- `developer_licenses` row con `country_scope`, `max_subkeys`.
- Capacidad de emitir hasta `max_subkeys` API keys "hijas" (`licensed_keys`).
- Cada subkey puede tener:
  - `client_label` ("Cliente Acme — store demo").
  - Subset de `country_scope` del padre.
  - Subset de scopes del padre.
- Quota agregada: el padre paga, las subkeys consumen del bucket compartido (o cada una con su propio sub-bucket si se configura).

### Endpoints

```
GET    /me/license                      # info de la licencia
POST   /me/license/keys                 # emitir subkey
PATCH  /me/license/keys/{id}            # cambiar label/scope
DELETE /me/license/keys/{id}            # revocar
GET    /me/license/usage                # uso desagregado por subkey
GET    /me/license/usage?subkey_id=X    # uso de una subkey específica
```

### Modelo de cobro Developer

- Precio fijo USD 99/mes incluye 50 subkeys + scope geográfico definido.
- Cada subkey adicional sobre el límite: USD 1/mes.
- Cada país adicional al scope: USD 10/mes.
- Volumen de requests no se cobra extra (vs el modelo Pro).

## Plugin marketplace

Modelo distinto a suscripción API:

1. Usuario compra plugin en Shopify/PrestaShop marketplace (one-time o recurring del marketplace).
2. Plugin envía `POST /plugins/shopify/activate` con `purchase_token` + `shop_domain`.
3. Backend valida token contra API del marketplace.
4. Backend crea `plugin_keys` row + emite `api_key` interna con scope limitado.
5. Plugin recibe la API key y la guarda.
6. Cuando el plugin llama `/v1/*`, usa `X-Plugin-Token: <purchase_token>` (alternativa al `X-Api-Key`).
7. **No hay quota individual** — plugin paga por uso del marketplace, no por request.
8. Si el usuario cancela el plugin → marketplace envía webhook → backend setea `revoked_at`.

### Revenue share Shopify

Shopify cobra 20% de los ingresos por apps. Considerar al fijar precio.

### PrestaShop addons

One-time payment + opcional mantenimiento anual. Backend valida `purchase_token` contra `addons.prestashop.com`.

## Geographic licensing (req. 8)

Implementación en middleware `CountryScopeGuard` (ver [09-auth.md](09-auth.md)):

- Pro: usuario elige hasta 5 países al suscribir, cada extra cobra adicional.
- Developer License: scope explícito en `developer_licenses.country_scope`.
- Free: 1 país a elegir al registrarse, modificable 1 vez/mes.
- Enterprise: global por default.

Si una request va a `/v1/{country}/...` y `country.upper()` no está en `allowed_countries` → 403 con problem+json explicando qué países cubre el plan.

## Tests

- Free user → 100 requests del día → request 101 → 429.
- Pro user 5 países → request a 6º país → 403.
- Developer user revoca subkey → siguiente request con esa key → 401 en < 1s (cache invalidada).
- Stripe webhook duplicado → segundo procesamiento es idempotente.
- Plugin activation → `X-Plugin-Token` funciona; revocación → 401.
