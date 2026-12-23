# Spec 06 — Providers (trait `ExchangeProvider`)

## Filosofía

Cada fuente (banco central, banco comercial, casa de cambio, exchange, agregador) implementa el trait `ExchangeProvider`. El núcleo del sistema (handlers, scheduler, importer) no conoce a las fuentes individuales — todo va por trait objects.

**Agregar un proveedor nuevo = crear un módulo que implementa el trait + insertar fila en `providers`.** No requiere tocar handlers ni scheduler.

## Layout

```
src/providers/
├── mod.rs              # trait, registry, errores, tipos compartidos
├── validity.rs         # motor declarativo de validity_rule
├── ve/
│   ├── mod.rs
│   ├── bcv.rs          # BCV (Banco Central de Venezuela)
│   ├── binance_p2p.rs  # Binance P2P USDT/VES — dólar paralelo (spec 15)
│   └── promedio.rs     # agregador BCV + Binance (spec 15)
├── ar/
│   ├── mod.rs
│   └── bcra.rs         # BCRA (Banco Central de la República Argentina)
├── co/
│   └── banrep.rs
├── mx/
│   └── banxico.rs
└── pe/
    └── bcrp.rs
```

## Trait

Separado por rol (segregación de interfaces): lo estático por un lado y la única operación con I/O por otro. `ExchangeProvider` es la unión de ambos, con impl blanket, así que `Arc<dyn ExchangeProvider>` sirve para todo (registry, scheduler, ruta HTTP).

```rust
/// Hechos estáticos, sin I/O.
pub trait ProviderDescriptor: Send + Sync {
    fn metadata(&self) -> ProviderMetadata;
    fn supported_currencies(&self) -> Vec<CurrencyCode>;
    fn schedule_hint(&self) -> ScheduleHint;
    fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow { ValidityWindow::immediate(published_at) }
    fn allow_live_fetch(&self) -> bool { true }
    fn trade_sides(&self) -> Vec<TradeSide> { vec![TradeSide::Mid] }
    fn default_trade_side(&self) -> TradeSide { /* el primero de trade_sides */ }
    fn cache_ttl_hint(&self) -> Option<Duration> { None }
    fn route_aliases(&self) -> Vec<String> { Vec::new() }
    fn average_currency(&self, currency: &str) -> String { currency.to_string() }
}

/// La única operación con I/O. El scheduler la envuelve con retry policy y lock.
#[async_trait]
pub trait RateFetcher: Send + Sync {
    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError>;
}

pub trait ExchangeProvider: ProviderDescriptor + RateFetcher {}
impl<T: ProviderDescriptor + RateFetcher + ?Sized> ExchangeProvider for T {}
```

Los archivos históricos en bulk **no** los parsea el provider: los procesa el importador nativo guiado por spec (spec 08). El antiguo `parse_bulk` / `BulkSource` se eliminó porque ninguna fuente lo implementaba.

## Tipos

```rust
pub struct ProviderMetadata {
    pub code: String,                  // "ve_bcv"
    pub name: String,                  // "Banco Central de Venezuela"
    pub country_iso2: String,          // "VE"
    pub kind: ProviderKind,
    pub base_currency: CurrencyCode,   // "VES"
    pub base_url: Option<String>,
}

pub struct ScheduleHint {
    pub cron: String,                  // "0 16 * * THU,FRI"
    pub timezone: String,              // "America/Caracas"
}

pub struct FetchContext {
    pub now: DateTime<Utc>,
    pub previous_hashes: HashMap<CurrencyCode, String>,  // para detectar "no cambió"
    pub timeout: Duration,
    pub user_agent: String,
}

pub struct RawRate {
    pub currency: CurrencyCode,
    pub rate: Decimal,
    pub inverted_rate: Option<Decimal>,
    pub published_at: DateTime<Utc>,
    pub source_hash: String,
    pub raw: serde_json::Value,        // payload original (HTML snippet, JSON crudo)
}


pub struct ValidityWindow {
    pub valid_from: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
}

#[derive(thiserror::Error, Debug)]
pub enum ProviderError {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("rate not found in source")]
    NotFound,
    #[error("source returned no change since previous fetch")]
    NoChange,
    #[error("source rate-limited us")]
    RateLimited { retry_after_s: u64 },
    #[error("source schema changed unexpectedly")]
    SchemaChanged(String),
}
```

## Registry

```rust
pub struct ProviderRegistry {
    inner: Arc<HashMap<String, Arc<dyn ExchangeProvider>>>,
}

impl ProviderRegistry {
    /// Bootstrap lee la tabla `providers` y registra solo los activos.
    pub async fn bootstrap(db: &PgPool) -> Self {
        let mut map: HashMap<String, Arc<dyn ExchangeProvider>> = HashMap::new();

        // Cada implementación se compila en el binario y se registra explícitamente:
        map.insert("ve_bcv".into(), Arc::new(ve::bcv::BcvProvider::new()));
        map.insert("ar_bcra".into(), Arc::new(ar::bcra::BcraProvider::new()));
        // ... etc

        Self { inner: Arc::new(map) }
    }

    pub fn get(&self, code: &str) -> Option<Arc<dyn ExchangeProvider>> {
        self.inner.get(code).cloned()
    }

    pub fn list_codes(&self) -> Vec<String> {
        self.inner.keys().cloned().collect()
    }
}
```

## Retry policy (consumida por scheduler)

`providers.retry_policy` JSONB:

```json
{
  "max_attempts": 4,
  "base_delay_s": 60,
  "max_delay_s": 1800,
  "jitter": true
}
```

```rust
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_s: u64,
    pub max_delay_s: u64,
    pub jitter: bool,
}

impl RetryPolicy {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exp = self.base_delay_s.saturating_mul(2u64.pow(attempt - 1));
        let capped = exp.min(self.max_delay_s);
        let with_jitter = if self.jitter {
            (capped as f64 * (0.5 + rand::random::<f64>() * 0.5)) as u64
        } else { capped };
        Duration::from_secs(with_jitter)
    }
}
```

## Ejemplo: implementación BCV

```rust
pub struct BcvProvider { client: reqwest::Client }

#[async_trait]
impl ExchangeProvider for BcvProvider {
    fn metadata(&self) -> ProviderMetadata {
        ProviderMetadata {
            code: "ve_bcv".into(),
            name: "Banco Central de Venezuela".into(),
            country_iso2: "VE".into(),
            kind: ProviderKind::CentralBank,
            base_currency: "VES".into(),
            base_url: Some("https://www.bcv.org.ve/".into()),
        }
    }

    fn supported_currencies(&self) -> &[CurrencyCode] {
        &["USD", "EUR", "CNY", "RUB", "TRY"]
    }

    fn schedule_hint(&self) -> ScheduleHint {
        ScheduleHint {
            cron: "0 16,16 * * THU,FRI".into(),  // jue/vie 16:00
            timezone: "America/Caracas".into(),
        }
    }

    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
        let html = self.client.get(self.metadata().base_url.unwrap())
            .timeout(ctx.timeout)
            .send().await?
            .text().await?;
        let doc = scraper::Html::parse_document(&html);
        // ... parser CSS selectors ... → Vec<RawRate>
    }
}
```

## Providers registrados

| Code | Kind | País | Publica | Spec |
|---|---|---|---|---|
| `ve_bcv` | `central_bank` | VE | USD, EUR, CNY, RUB, TRY vs VES | [13](13-domain-rules.md) |
| `ve_binance_p2p` | `p2p` | VE | USDT/VES en `buy` y `sell` (dólar paralelo) | [15](15-provider-binance-p2p.md) |
| `ve_dolar_promedio` | `aggregator` | VE | USD/VES = media de BCV + Binance `buy` | [15](15-provider-binance-p2p.md) |

## Convenciones

- **Codes:** `{country_iso2_lower}_{provider_short}`. Ej: `ve_bcv`, `ar_bcra`, `co_banrep`, `mx_banxico`.
- **Providers con libro de órdenes** (`kind = 'p2p'`, exchanges) devuelven **una `RawRate` por lado** — `trade_side = 'buy'` y `'sell'` — y **nunca los promedian entre sí**: el spread es un dato, no ruido. Los providers de fuente única (bancos centrales) usan `trade_side = 'mid'`. Ver [spec 02](02-database.md#4-rates) y [spec 15](15-provider-binance-p2p.md).
- **Providers agregadores** (`kind = 'aggregator'`) **deben** poblar `contributing_sources` con las fuentes y los `rates_id` que alimentaron el cálculo, para que el resultado sea auditable y reproducible.
- Un provider **NO** decide si publica — sólo expone `fetch()`. La lógica de "es horario de fetch" la maneja el scheduler.
- Un provider **NO** persiste — devuelve `Vec<RawRate>`. La capa de servicio decide qué hacer con los datos.
- Un provider **NO** maneja cache — eso es transversal.
- Si la fuente no cambió → devolver `Err(ProviderError::NoChange)` (no `Ok(vec![])`). Permite al scheduler distinguir.

## Checklist para agregar un proveedor

Ver [`playbooks/new-provider.md`](../playbooks/new-provider.md).
