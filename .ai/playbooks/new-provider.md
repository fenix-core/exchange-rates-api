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

> **Convenciones de código ([ADR 0009](../decisions/0009-code-conventions.md)):** identificadores + comentarios + logs en inglés. Naming descriptivo. Excepción: nombres propios de bancos/monedas (`BCV`, `BCRA`, `VES`, `dolartoday`) se escriben tal cual son oficialmente.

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
    ExchangeProvider, ProviderMetadata, ProviderKind, ScheduleHint,
    FetchContext, RawRate, BulkSource, ProviderError, CurrencyCode,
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

#[async_trait]
impl ExchangeProvider for {ProviderName}Provider {
    fn metadata(&self) -> ProviderMetadata {
        ProviderMetadata {
            code: "{provider_code}".into(),
            name: "{Nombre humano}".into(),
            country_iso2: "{ISO2}".into(),
            kind: ProviderKind::{Variant},
            base_currency: "{LOCAL}".into(),
            base_url: Some("{url}".into()),
        }
    }

    fn supported_currencies(&self) -> &[CurrencyCode] {
        &["USD", "EUR" /* ... */]
    }

    fn schedule_hint(&self) -> ScheduleHint {
        ScheduleHint {
            cron: "0 16 * * MON-FRI".into(),  // ajustar
            timezone: "America/...".into(),
        }
    }

    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
        // 1. HTTP GET (o POST a una API)
        let response = self.client.get("{url}")
            .timeout(ctx.timeout)
            .send().await?;

        // 2. Parsear (HTML con scraper / JSON con serde)
        let body = response.text().await?;
        // ...

        // 3. Construir Vec<RawRate>
        let rates = vec![/* ... */];

        // 4. Si nada cambió respecto a previous_hashes → Err(NoChange)
        if all_hashes_unchanged(&rates, &ctx.previous_hashes) {
            return Err(ProviderError::NoChange);
        }

        Ok(rates)
    }

    fn parse_bulk(&self, raw: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
        // Si la fuente publica histórico en CSV/JSON, implementar el parser aquí.
        // Si no, devolver Err(InvalidBulkFormat("provider no soporta bulk".into()))
        unimplemented!()
    }
}
```

### 4. Registrar en `ProviderRegistry`

En `src/providers/mod.rs` dentro de `ProviderRegistry::bootstrap`:

```rust
map.insert(
    "{provider_code}".into(),
    Arc::new({country}::{provider_short}::{ProviderName}Provider::new()),
);
```

### 5. Insertar fila en la tabla `providers`

Crear migración `migrations/{timestamp}_add_provider_{code}.sql`:

```sql
INSERT INTO providers (code, name, country_iso2, kind, base_currency, base_url, schedule_cron, validity_rule, retry_policy, active)
VALUES (
    '{provider_code}',
    '{Nombre humano}',
    '{ISO2}',
    '{kind}',
    '{LOCAL}',
    '{url}',
    '{cron}',
    '{validity_rule_json}'::jsonb,
    '{"max_attempts":3,"base_delay_s":60,"max_delay_s":900,"jitter":true}'::jsonb,
    true
);
```

Asegurarse que `{LOCAL}` exista en `currencies`. Si no, agregarla en la misma migración.

### 6. Asegurar `country` en `countries`

Si es un país nuevo, agregar:

```sql
INSERT INTO countries (iso2, name, default_timezone, holidays_calendar)
VALUES ('AR', 'Argentina', 'America/Argentina/Buenos_Aires', 'AR')
ON CONFLICT DO NOTHING;
```

### 7. Tests

Crear `tests/providers/{country}/{provider_short}_test.rs`:

```rust
#[tokio::test]
async fn fetch_returns_expected_currencies() {
    // Mock con wiremock o snapshot del HTML real
    let provider = {ProviderName}Provider::new();
    let ctx = FetchContext { /* ... */ };
    let rates = provider.fetch(&ctx).await.unwrap();

    let codes: Vec<_> = rates.iter().map(|r| r.currency.as_str()).collect();
    assert!(codes.contains(&"USD"));
}

#[test]
fn validity_window_uses_rule_from_db() {
    // Si tiene validity_rule especial, testear con casos reales
}

#[test]
fn parse_bulk_csv_sample() {
    // Si soporta bulk, parsear un CSV de muestra y verificar conteo + primer/último row
}
```

### 8. Documentar en `current-state.md`

Actualizar [`../context/current-state.md`](../context/current-state.md) sección de providers existentes.

### 9. Verificación end-to-end

Con la app corriendo + DB + Redis:

```bash
# 1. Aplicar migración
sqlx migrate run

# 2. Reload scheduler
curl -X POST http://localhost:8181/admin/scheduler/reload \
    -H "Authorization: Bearer $ADMIN_JWT"

# 3. Forzar fetch manual
curl -X POST http://localhost:8181/admin/providers/{provider_code}/fetch \
    -H "Authorization: Bearer $ADMIN_JWT"

# 4. Consultar
curl http://localhost:8181/v1/{country}/{provider_short}/usd
```

Resultado esperado: tasa con `previous_rate`, `change.direction`, `valid_from`, `valid_until` correctos.

## Checklist final

- [ ] Módulo `src/providers/{country}/{provider_short}.rs` creado.
- [ ] Trait `ExchangeProvider` implementado completo (metadata, supported_currencies, schedule_hint, fetch, parse_bulk si aplica).
- [ ] Registrado en `ProviderRegistry::bootstrap`.
- [ ] Migración con INSERT en `providers` (+ `currencies` si nueva moneda).
- [ ] País agregado en `countries` si es nuevo.
- [ ] `validity_rule` definida (o omitida si `immediate`).
- [ ] Holidays cargados en `holidays` si el país es nuevo.
- [ ] Tests de fetch + (opcional) parse_bulk + (opcional) validity.
- [ ] Documentado en `current-state.md`.
- [ ] Verificado end-to-end con curl.

## Errores comunes

- **Olvidar `published_at` en zona local correcta:** la fuente publica en hora local, pero `RawRate.published_at` debe ser `DateTime<Utc>`. Usar `chrono_tz` para convertir.
- **No setear `source_hash`:** sin hash, el scheduler no puede detectar "no cambió" y reintentará indefinidamente.
- **Usar `f64` para tasas:** ¡siempre `Decimal`! Ver [`../decisions/0002-decimal-precision.md`](../decisions/0002-decimal-precision.md).
- **Hardcodear validity en código:** debe ir en `validity_rule` JSONB en DB. Ver [`../decisions/0003-validity-rule-jsonb.md`](../decisions/0003-validity-rule-jsonb.md).
- **No manejar `NoChange`:** devolver `Ok(vec![])` cuando nada cambió hace que el scheduler crea que fetch fue exitoso sin tasas. Devolver `Err(ProviderError::NoChange)` para que el scheduler reintente con backoff.
