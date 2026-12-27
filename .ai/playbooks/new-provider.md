---
name: new-provider
description: >
  Use this agent when adding a new exchange rate source (central bank, commercial bank,
  exchange house, P2P exchange, or aggregator) to the API. Ensures the new provider follows
  the ExchangeProvider trait, registers correctly, persists via migration, and ships with tests.
  Triggers on requests like "add provider X", "implement BCRA", "scrape new source", or
  "agregar banco/casa de cambio/fuente".
tools: Read, Write, Edit, Bash, Grep, Glob
---

# Agente: Agregar un nuevo proveedor de tasas

> Checklist completo para implementar un nuevo `ExchangeProvider` (banco central, casa de cambio, exchange, agregador). Reusable cada vez que se agrega una fuente.

> **Skills relacionados:** invocar `rust-best-practices` al escribir el módulo del provider; invocar `postgresql-expert` para diseñar la migración con índices óptimos.

> **Convenciones de código ([ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md)):** identificadores + comentarios + logs en inglés. Naming descriptivo. Excepción: nombres propios de bancos/monedas (`BCV`, `BCRA`, `VES`, `dolartoday`) se escriben tal cual son oficialmente.

## Información requerida del usuario

Antes de empezar, recolectar:

1. **País** (ISO2): `VE`, `AR`, `CO`, `MX`, …
2. **Nombre de la fuente:** "Banco Central de Argentina", "Casa de cambio Acme", etc.
3. **Tipo:** `central_bank`, `commercial_bank`, `exchange_house`, `p2p`, `aggregator`.
4. **Base currency:** moneda local (`ARS`, `COP`, …).
5. **Monedas que publica:** lista de quote currencies (`USD`, `EUR`, …).
6. **URL de la fuente:** dónde se obtiene la tasa (HTML scrapeable, JSON API, RSS, etc.).
7. **Horario de publicación:** ¿diario? ¿días hábiles? ¿hora específica?
8. **Validity rule:** ¿la tasa vale desde la publicación o desde el día siguiente hábil? (Ver [`../specs/13-domain-rules.md`](../specs/13-domain-rules.md))
9. **¿Tiene formato de bulk import (CSV)?** Si sí, schema y ejemplo.

## Pasos de implementación

### 1. Definir el código del provider

Convención: `{country_iso2_lower}_{nombre_corto}`.

Ejemplos: `ve_bcv`, `ar_bcra`, `co_banrep`, `mx_banxico`, `ve_dolartoday`, `ar_dolar_blue`.

### 2. Crear el módulo del provider

```
src/providers/{country_iso2}/{provider_short}.rs
```

Si no existe el módulo del país, crear `src/providers/{country_iso2}/mod.rs` y agregarlo en `src/providers/mod.rs`.

### 3. Implementar el trait `ExchangeProvider`

Esqueleto (ver [`../specs/06-providers.md`](../specs/06-providers.md) para tipos):

```rust
use async_trait::async_trait;
use crate::providers::{
    ProviderDescriptor, RateFetcher, ProviderMetadata, ProviderKind, ScheduleHint,
    FetchContext, RawRate, ProviderError, CurrencyCode,
};

pub struct {ProviderName}Provider {
    client: reqwest::Client,
}

impl {ProviderName}Provider {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent("ExchangeRatesAPI/1.0")
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("reqwest client"),
        }
    }
}

// Hechos estáticos (sin I/O).
impl ProviderDescriptor for {ProviderName}Provider {
    fn metadata(&self) -> ProviderMetadata {
        ProviderMetadata {
            code: "{provider_code}".into(),          // {country}_{short}, igual que providers.code
            slug: "{provider_short}".into(),         // segmento público: /v1/{country}/{slug}
            display_name: "{SIGLA}".into(),          // `source` en las respuestas
            name: "{Nombre humano}".into(),
            description: "{Una línea para /v1/{country}}".into(),
            country_code: "{ISO2}".into(),
            kind: ProviderKind::{Variant},
            base_currency: "{LOCAL}".into(),
            base_url: Some("{url}".into()),
        }
    }

    fn supported_currencies(&self) -> Vec<CurrencyCode> {
        vec!["USD".into() /* ... */]
    }

    fn schedule_hint(&self) -> ScheduleHint {
        ScheduleHint {
            cron: "0 0 16 * * MON-FRI".into(),  // 6 campos: empieza en segundos
            timezone: "America/...".into(),
        }
    }
}

// La única operación con I/O.
#[async_trait]
impl RateFetcher for {ProviderName}Provider {
    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
        // 1. HTTP — cliente de `providers::http::build_client` (UA de navegador)
        let response = self.client.get(&self.endpoint)
            .timeout(ctx.timeout)
            .send().await?;
        // 429 → RateLimited (Retry-After), 403/otros → SchemaChanged
        http::check_status(response.status(), response.headers())?;

        // 2. Parsear en una fn pura `parse_response(&str)` (testeable sin red).
        //    Números JSON → `http::decimal_from_raw(&RawValue)`, nunca f64.
        let body = response.text().await?;
        // ...

        // 3. Construir Vec<RawRate>
        let rates = vec![/* ... */];

        // 4. Si nada cambió respecto a previous_hashes → Err(NoChange)
        //    (`source_hash` = `providers::rate_source_hash(currency, rate, published_at)`)
        if latest_rates_unchanged(&rates, &ctx.previous_hashes) {
            return Err(ProviderError::NoChange);
        }

        Ok(rates)
    }
}
// El histórico oficial se describe como formato nativo declarativo en
// `bulk_format_versions` (spec 08) — no lo parsea el provider.
```

### 4. Registrar en el catálogo

En `src/providers/catalog.rs`: exponer `pub const CODE` en el módulo, agregarlo a `KNOWN_PROVIDERS` y sumar su caso en `build`:

```rust
{country}::{provider_short}::CODE => Ok(Arc::new({country}::{provider_short}::{ProviderName}Provider::new())),
```

Con eso quedan servidas `/v1/{country}`, `/v1/{country}/{slug}[/{currency}]` y `/history`, y el scheduler crea su job si la fila de `providers` tiene `schedule_cron`. Si necesita una credencial, declararla en `ProvidersConfig` y devolver `Unavailable::MissingSetting` cuando falte (ver Banxico).

### 5. Migración con país, moneda y proveedor

Tomar como modelo `migrations/20261002020000_seed_ar_co_mx_catalog.sql`. Las filas se enlazan por id, resuelto con una subconsulta:

```sql
INSERT INTO countries (code, name, region, dial_code, default_timezone, holidays_calendar)
VALUES ('{ISO2}', '{País}', 'LATAM', '+{dial}', '{America/...}', '{ISO2}')
ON CONFLICT (code) DO NOTHING;

INSERT INTO currencies (code, iso_numeric, name, symbol, decimals, is_crypto)
VALUES ('{LOCAL}', {iso_numeric}, '{Nombre}', '$', 2, false)
ON CONFLICT (code) DO NOTHING;

INSERT INTO providers (
    code, name, description,
    countries_id, kind, base_currencies_id,
    base_url, schedule_cron, validity_rule
) VALUES (
    '{provider_code}', '{Nombre humano}', '{Descripción}',
    (SELECT countries_id FROM countries WHERE code = '{ISO2}'),
    'central_bank'::provider_kind,
    (SELECT currencies_id FROM currencies WHERE code = '{LOCAL}'),
    '{url}', '0 0 16 * * MON-FRI',
    '{"type": "immediate", "timezone": "{America/...}"}'::jsonb
) ON CONFLICT (code) DO NOTHING;
```

### 6. Monedas y feriados

- Registrar en `provider_currencies` las monedas que publica, como hace esa misma migración.
- País nuevo: cargar sus feriados en `holidays` si alguna regla depende de ellos.

### 7. Tests

En el mismo módulo (`#[cfg(test)]`), siguiendo `src/providers/ar/bcra.rs`:

```rust
#[test]
fn parses_live_sample() {
    // Respuesta real capturada (anotar fecha) → parse_response(..)
}

#[tokio::test]
async fn fetch_maps_rate_limit_and_waf_block() {
    // `providers::mock_http::serve(status, body, headers)` + `with_endpoint(url)`
    // verifica query/headers enviados y el mapeo 429/403 → ProviderError
}

#[tokio::test]
async fn live_fetch() {
    // solo con LIVE_PROVIDER_TESTS=1 — CI nunca depende de terceros
}

#[test]
fn validity_window_uses_rule_from_db() {
    // Si tiene validity_rule especial, testear con casos reales
}

```

### 8. Documentar en `current-state.md`

Actualizar [`../context/current-state.md`](../context/current-state.md) sección de providers existentes.

### 9. Verificación end-to-end

Con la app corriendo + DB + Redis:

```bash
# 1. Aplicar migración
sqlx migrate run

# 2. Reiniciar la app: el log debe mostrar "Registered provider fetch job. provider=…"

# 3. Consultar (sin datos en DB, el handler hace un fetch en vivo si
#    `allow_live_fetch()`, persiste y responde)
curl http://localhost:8181/v1/{country}/{provider_short}/usd
curl "http://localhost:8181/v1/{country}/{provider_short}/usd/history?granularity=daily"
```

Resultado esperado: tasa con `previous_rate`, `change.direction`, `valid_from`, `valid_until` correctos.

## Checklist final

- [ ] Módulo `src/providers/{country}/{provider_short}.rs` creado.
- [ ] `ProviderDescriptor` (metadata, supported_currencies, schedule_hint, …) y `RateFetcher` (fetch) implementados.
- [ ] Registrado en `src/providers/catalog.rs` (`KNOWN_PROVIDERS` y `build`).
- [ ] Migración con INSERT en `providers` (+ `currencies` si nueva moneda).
- [ ] País agregado en `countries` si es nuevo.
- [ ] `validity_rule` definida (o omitida si `immediate`).
- [ ] Holidays cargados en `holidays` si el país es nuevo.
- [ ] Tests de fetch + (opcional) validity.
- [ ] Documentado en `current-state.md`.
- [ ] Verificado end-to-end con curl.

## Errores comunes

- **Olvidar `published_at` en zona local correcta:** la fuente publica en hora local, pero `RawRate.published_at` debe ser `DateTime<Utc>`. Usar `chrono_tz` para convertir.
- **No setear `source_hash`:** sin hash, el scheduler no puede detectar "no cambió" y reintentará indefinidamente.
- **Usar `f64` para tasas:** ¡siempre `Decimal`! Ver [`../decisions/0002-decimal-precision.md`](../decisions/0002-decimal-precision.md).
- **Hardcodear validity en código:** debe ir en `validity_rule` JSONB en DB. Ver [`../decisions/0003-validity-rule-jsonb.md`](../decisions/0003-validity-rule-jsonb.md).
- **No manejar `NoChange`:** devolver `Ok(vec![])` cuando nada cambió hace que el scheduler crea que fetch fue exitoso sin tasas. Devolver `Err(ProviderError::NoChange)` para que el scheduler reintente con backoff.
