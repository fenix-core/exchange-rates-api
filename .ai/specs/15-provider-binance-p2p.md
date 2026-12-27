# Spec 15 — Provider Binance P2P (USDT) + agregador Dólar Promedio

> **Origen del conocimiento.** El endpoint, el payload y el algoritmo documentados acá son **hechos sobre una API pública de terceros** (Binance), verificados de forma independiente. No se copió ni tradujo código de terceros: cualquier implementación se escribe desde esta especificación. Ver [Anexo A](#anexo-a--procedencia-y-licencia).

## Motivación

El BCV publica la tasa **oficial**. El mercado real venezolano opera contra el **dólar paralelo**, cuyo proxy más líquido y consultable es el precio del **USDT** en el P2P de Binance. Sin esa serie, la API cuenta la mitad de la historia.

Este spec define:

1. Un provider `ve_binance_p2p` (`kind = 'p2p'`) que publica **USDT/VES** en sus dos lados (`buy` / `sell`).
2. Un provider agregador `ve_dolar_promedio` (`kind = 'aggregator'`) que promedia oficial + paralelo.
3. Los cambios de esquema que ambos requieren.

---

## 1. Fuente upstream

```
POST https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search
Content-Type: application/json
```

Es la misma API que alimenta la pantalla pública de P2P de Binance. No requiere API key ni autenticación.

### Payload

16 campos. Solo **5 son variables**; el resto son constantes que definen el universo de anuncios consultado.

```json
{
  "fiat": "VES",
  "page": 1,
  "rows": 20,
  "tradeType": "BUY",
  "asset": "USDT",
  "transAmount": "10000",
  "countries": [],
  "proMerchantAds": false,
  "shieldMerchantAds": false,
  "filterType": "tradable",
  "periods": [],
  "additionalKycVerifyFilter": 0,
  "publisherType": null,
  "payTypes": [],
  "classifies": ["mass", "profession", "fiat_trade"],
  "tradedWith": false,
  "followed": false
}
```

| Campo | Valor | Semántica |
|---|---|---|
| `fiat` | variable | Moneda local. `VES` para Venezuela. |
| `asset` | variable | Cripto. `USDT` (el enum admite también `USDC`, `DAI`). |
| `tradeType` | variable | `BUY` \| `SELL`. Ver [§3](#3-buy-vs-sell). |
| `rows` | variable, **máx 20** | Límite duro de la API. Pedir más devuelve error. |
| `page` | `1` | **No se pagina.** Solo interesa el top del libro. |
| `transAmount` | `"10000"` (configurable: `BINANCE_P2P_TRANS_AMOUNT`) | Monto de referencia en `fiat`. **Filtra anuncios no operables** para un usuario típico. String, no número. Ver nota abajo. |
| `filterType` | `"tradable"` | Solo anuncios con stock y dentro de horario. Filtro de calidad server-side. |
| `publisherType` | `null` | No discrimina merchant vs usuario común. |
| `payTypes` | `[]` | Todos los métodos de pago (Pago Móvil, Banesco, Zelle…). |
| `countries` | `[]` | Sin filtro geográfico. |
| `classifies` | `["mass","profession","fiat_trade"]` | Las 3 clases de anuncio = universo completo. |
| `proMerchantAds` / `shieldMerchantAds` | `false` | No restringe a merchants Pro/Shield. |
| `additionalKycVerifyFilter` | `0` | Sin filtro KYC adicional. |
| `periods` / `tradedWith` / `followed` | `[]` / `false` / `false` | Sin filtros de antigüedad ni relación previa. |

> **`transAmount` es obligatorio en nuestra implementación.** Omitirlo (como hacen implementaciones ingenuas) mete en la muestra anuncios con mínimos irreales — p. ej. mínimo 50.000 VES — que ningún usuario común puede tomar, sesgando el promedio al alza. Es el parámetro de mayor impacto sobre la calidad del dato.
>
> **Corrección 2026-10-03 — `"100"` no funciona.** El valor original de esta spec (`"100"`) devolvió **cero anuncios** en ambos lados (verificado en vivo el 2026-10-02): 100 VES ≈ USD 0,10, por debajo del mínimo de cualquier anuncio. Con `"10000"` (≈ USD 10) la API devuelve 20 anuncios operables (BUY media 977,77 / SELL 970,55). Sin `transAmount` vuelve además un anuncio promocionado atípico (1024 vs ~975), lo que confirma que el filtro sí importa. Como el VES se devalúa, el monto es configurable por env y debe revisarse periódicamente.

### Respuesta

```jsonc
{
  "code": "000000",          // "000000" = OK. Cualquier otro valor ⇒ tratar como fallo.
  "data": [
    {
      "adv": {
        "price": "347.16",                 // string — el dato que nos interesa
        "minSingleTransAmount": "1000.00",
        "maxSingleTransAmount": "50000.00",
        "tradableQuantity": "820.44"
      },
      "advertiser": { "userType": "merchant", "monthFinishRate": 0.98 }
    }
    // … hasta `rows` elementos, ya ordenados por mejor precio
  ]
}
```

Binance devuelve los anuncios **ya ordenados** por mejor precio. Aun así, el cálculo no depende del orden.

### Headers y resiliencia

| Aspecto | Decisión |
|---|---|
| `User-Agent` | **De navegador**, no el default del cliente HTTP. Binance tolera clientes genéricos hoy, pero es frágil. |
| `Content-Type` | `application/json` |
| Timeout | 15 s |
| Conexión | Cliente `reqwest` reutilizado (keep-alive) |
| `429 Too Many Requests` | ⇒ `ProviderError::RateLimited { retry_after_s }`, respetando el header `Retry-After` si viene |
| `403 Forbidden` | ⇒ `ProviderError::SchemaChanged` (bloqueo WAF, no rate-limit — requiere intervención, no reintento ciego) |
| Body no-JSON | ⇒ `ProviderError::Parse` (típicamente Binance devolvió una página HTML de bloqueo) |
| `code != "000000"` o `data` vacío | ⇒ `ProviderError::NotFound` |

El backoff exponencial con jitter y la auditoría por intento **ya existen** en [`src/scheduler/job.rs`](../../src/scheduler/job.rs) y en la tabla `rate_fetch_attempts`; el provider no los reimplementa, solo devuelve el `ProviderError` correcto para que el scheduler decida.

---

## 2. Algoritmo de precio

```
fetch(fiat, asset, trade_type) -> RawRate:
    body     = payload(fiat, asset, trade_type, rows = 20, trans_amount = "10000")
    response = POST(endpoint, body)                    // 15 s timeout

    if response.code != "000000" or response.data is empty:
        return Err(NotFound)

    prices: Vec<Decimal> = response.data
        .map(|adv| Decimal::from_str(adv.adv.price))   // string -> Decimal, NUNCA f64
        .collect()

    average = sum(prices) / len(prices)
    median  = median_of(prices)

    rate = average        // valor canónico publicado
    // `median` viaja en `raw` y se expone en la respuesta de la API
```

### Reglas de cálculo

- **`rust_decimal::Decimal` en todo el flujo** — parseo, suma, división y persistencia (`NUMERIC(28,12)`). Nunca `f64` ([ADR 0002](../decisions/0002-decimal-precision.md)). El precio viene como **string** en el JSON de Binance, así que se parsea directo a `Decimal` sin pasar por punto flotante.
- **Mediana sobre lista par:** con `rows = 20` la mediana **promedia los dos elementos centrales** (posiciones 10 y 11 tras ordenar). No usar `sorted[n / 2]`.
- **Sin filtrado de outliers** en v1. La media del top-20 es sensible a anuncios extremos; por eso se publica **también la mediana**, que es robusta, y se deja al consumidor elegir. Recortar percentiles queda como mejora futura evaluable con datos reales.
- **Sin deduplicar por anunciante** en v1: un merchant con varios anuncios pesa varias veces. Documentado como limitación conocida.
- El resultado es un **promedio del top-20 del libro**, no el mejor precio. Típicamente queda 1-3 % por encima del primer anuncio en el lado `BUY`.

### `source_hash`

Hash sobre la lista de precios ordenada + `trade_side`. Permite que el scheduler detecte "no cambió" (`ProviderError::NoChange`) y evite filas redundantes, igual que el resto de providers.

---

## 3. BUY vs SELL

`tradeType` es la **perspectiva del usuario que navega**, no la del anunciante.

| `tradeType` | Qué ves | Lado | Significado en Venezuela |
|---|---|---|---|
| `BUY` | Anuncios donde **comprás USDT** pagando VES | *ask* (más alto) | Es lo que coloquialmente se llama "el Binance" / el dólar paralelo. **Referencia principal.** |
| `SELL` | Anuncios donde **vendés USDT** por VES | *bid* (más bajo) | Lado de venta |

- Se hacen **dos fetches independientes** por ciclo (uno por lado).
- Se persisten **dos filas separadas**, distinguidas por `trade_side`.
- **Nunca se promedian entre sí.** `BUY − SELL` es el *spread* del mercado paralelo (típicamente 0,5-2 % en VES) y es un dato en sí mismo, no ruido a suavizar.

---

## 4. Provider `ve_binance_p2p`

### Fila en `providers`

```sql
INSERT INTO providers (
    code, name, description,
    countries_id, kind, base_currencies_id,
    base_url, schedule_cron,
    retry_policy, validity_rule
)
VALUES (
    've_binance_p2p',
    'Binance P2P (USDT/VES)',
    'Precio del USDT en el mercado P2P de Binance para Venezuela. Referencia del dólar paralelo.',
    (SELECT countries_id FROM countries WHERE code = 'VE'),
    'p2p'::provider_kind,
    (SELECT currencies_id FROM currencies WHERE code = 'VES'),
    'https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search',
    '0 */30 * * * *',                                    -- cada 30 min (cron de 6 campos)
    '{"max_attempts":4,"base_delay_s":30,"max_delay_s":600,"jitter":true}'::jsonb,
    '{
        "type": "immediate",
        "timezone": "America/Caracas"
    }'::jsonb
);
```

> **`schedule_cron` es de 6 campos** (`seg min hora dom mes dow`) porque lo consume `tokio-cron-scheduler`. El BCV usa `'0 0 16 * * MON-FRI'`; cada 30 minutos es `'0 */30 * * * *'`.

### Por qué `validity_rule = immediate` y no `intraday`

`intraday` modela fuentes que publican en **horarios discretos y conocidos** (`publish_times: ["09:00","17:00"]` + `business_days`) — el patrón Dólar Today.

**Binance P2P es un mercado continuo 24/7 sin horario de publicación.** Cada poll supersede al anterior: `valid_from = published_at`, `valid_until = NULL` hasta que llegue la siguiente publicación — que es exactamente la semántica de `immediate` y del comentario de la columna `rates.valid_until` (*"NULL = until next publication"*).

Forzar `intraday` obligaría a inventar 48 slots artificiales y `business_days` de 7 días para simular continuidad. Ver [spec 13](13-domain-rules.md).

### Cache

TTL alineado a la cadencia de poll (~30 min), sobre la capa existente en [`src/cache/`](../../src/cache/). A diferencia de implementaciones ingenuas que consultan Binance en **cada request entrante**, acá el request sirve siempre desde cache o DB; solo el scheduler toca la fuente. Esto es lo que evita el rate-limit bajo tráfico.

---

## 5. Provider agregador `ve_dolar_promedio`

Media aritmética simple entre la tasa oficial y la paralela:

```
dolar_promedio = (ve_binance_p2p[USDT/VES, trade_side = 'buy'].rate + ve_bcv[USD/VES].rate) / 2
```

- **Sin ponderación.** Es el proxy que muchos comercios venezolanos usan para fijar precios: ni el oficial (inalcanzable) ni el paralelo puro.
- `kind = 'aggregator'`, `base_currency = VES`, moneda publicada `USD`.
- **`contributing_sources` (JSONB) es obligatorio** en cada fila generada — la columna existe justo para este caso. Registra las dos fuentes usadas y sus `rates_id`, de modo que el promedio sea auditable y reproducible:

```json
{
  "formula": "arithmetic_mean",
  "sources": [
    {"provider_code": "ve_bcv",         "rates_id": 12345, "rate": "36.4250",  "trade_side": "mid"},
    {"provider_code": "ve_binance_p2p", "rates_id": 12346, "rate": "347.1600", "trade_side": "buy"}
  ]
}
```

- Se recalcula cuando **cualquiera** de las dos fuentes publica. Si falta una de las dos, **no se publica** fila de promedio (no se inventa con un solo lado).
- `validity_rule` = `immediate`.

> El cross-rate fiat↔fiat vía USDT (`rate_f1→f2 = avg(USDT/f2, SELL) / avg(USDT/f1, BUY)`, no recíproco a propósito) queda **fuera de alcance** de este spec. Es una feature de remesas/arbitraje que requiere multi-fiat y se evaluará por separado.

---

## 6. Cambios de esquema

### 6.1 `currencies.code` — bloqueador para USDT

`code` es hoy `CHAR(3)`. **`USDT` tiene 4 caracteres y no entra** (tampoco `USDC`; `DAI` sí). El comentario de la columna ya anticipaba cripto (*"or crypto convention"*) pero el tipo no lo soporta.

```sql
ALTER TABLE currencies ALTER COLUMN code TYPE VARCHAR(10);

INSERT INTO currencies (code, iso_numeric, name, symbol, decimals, is_crypto)
VALUES ('USDT', NULL, 'Tether USD', '₮', 6, true)
ON CONFLICT (code) DO NOTHING;
```

`iso_numeric` queda `NULL` (las cripto no tienen ISO 4217), `is_crypto = true`.

### 6.2 `rates.trade_side` — dimensión bid/ask

`rates` no distingue lado. Sin esa dimensión, BUY y SELL del mismo instante colisionan contra `UNIQUE (providers_id, currencies_id, published_at)`.

```sql
CREATE TYPE rates_trade_side AS ENUM ('mid', 'buy', 'sell');

ALTER TABLE rates
    ADD COLUMN trade_side rates_trade_side NOT NULL DEFAULT 'mid';
```

**Por qué `NOT NULL DEFAULT 'mid'` y no nullable:** en PostgreSQL los `NULL` se consideran **distintos entre sí** dentro de un `UNIQUE`. Una columna nullable rompería la deduplicación de todos los providers existentes (permitiría filas duplicadas con `trade_side IS NULL`). Con `NOT NULL DEFAULT 'mid'` las filas actuales se backfillean solas y la semántica de dedup queda intacta.

`'mid'` significa *tasa única, sin lado* — el caso del BCV y de cualquier banco central, que publica un valor y no un par bid/ask.

Hay que **reemplazar la constraint y ampliar los índices**:

```sql
ALTER TABLE rates DROP CONSTRAINT rates_providers_id_currencies_id_published_at_key;
ALTER TABLE rates ADD CONSTRAINT rates_provider_currency_published_side_key
    UNIQUE (providers_id, currencies_id, published_at, trade_side);

DROP INDEX idx_rates_lookup;
CREATE INDEX idx_rates_lookup ON rates(providers_id, currencies_id, trade_side, valid_from DESC)
    WHERE is_active;

DROP INDEX idx_rates_history;
CREATE INDEX idx_rates_history ON rates(providers_id, currencies_id, trade_side, published_at DESC);
```

### 6.3 Seeds

- `provider_currencies`: `ve_binance_p2p` → `USDT`; `ve_dolar_promedio` → `USD`.
- Filas de `providers` de [§4](#4-provider-ve_binance_p2p) y [§5](#5-provider-agregador-ve_dolar_promedio).

---

## 7. Endpoints

Consistentes con [spec 04](04-rest-api.md). `trade_side` es query param opcional; por defecto `buy` en providers P2P (el lado de referencia) y `mid` en el resto.

| Método | Path | Notas |
|---|---|---|
| `GET` | `/v1/ve/binance/usdt` | Último USDT/VES. `?trade_side=buy\|sell` (default `buy`) |
| `GET` | `/v1/ve/binance/usdt/history` | Histórico, con rango + paginación estándar |
| `GET` | `/v1/ve/promedio/usd` | Dólar promedio (BCV + Binance) |

Forma de la respuesta (extiende el `RateResponse` existente):

```jsonc
{
  "provider": "ve_binance_p2p",
  "currency": "USDT",
  "base_currency": "VES",
  "trade_side": "buy",
  "rate": "347.162500000000",        // string SIEMPRE (ADR 0002)
  "median_rate": "347.010000000000", // específico de providers P2P
  "sample_size": 20,
  "published_at": "2026-07-20T13:30:00Z",
  "valid_from": "2026-07-20T13:30:00Z",
  "valid_until": null
}
```

### Contrato de historial — dos anti-patrones a evitar

1. **Filtros de rango independientes.** `start_date` y `end_date` se aplican **por separado**; pasar solo uno filtra por ese extremo. (Ignorar ambos cuando falta uno es silenciosamente incorrecto.)
2. **Rango vacío ⇒ `200` con lista vacía**, nunca `404`. Un `404` significa "el recurso no existe", no "no hay datos en ese rango".

Además, la respuesta paginada debe incluir `skip`/`limit` además del total, para que el cliente pueda paginar sin recordar sus propios parámetros.

---

## 8. Limitaciones conocidas (v1)

| Limitación | Impacto | Mitigación futura |
|---|---|---|
| Sin recorte de outliers | La media es sensible a anuncios extremos | Se publica también la mediana; evaluar recorte de percentiles con datos reales |
| Sin deduplicar por anunciante | Un merchant con N anuncios pesa N veces | Agrupar por `advertiser` antes de promediar |
| `transAmount` fijo en VES (`"10000"` por default) | El precio refleja una operación de ese tamaño; con la devaluación el monto queda chico y hay que subirlo | Expresarlo en USD y convertir con la última tasa BCV; o parametrizar por tier |
| Solo `page = 1` (top 20) | No refleja profundidad del libro | Suficiente como referencia de precio; paginar sería otro producto |
| Dependencia de una API no documentada | Binance puede cambiarla o bloquearla sin aviso | `SchemaChanged` explícito + alerta; el histórico persistido no se pierde |

---

## Anexo A — Procedencia y licencia

El conocimiento de esta spec (endpoint, forma del payload, semántica de `tradeType`, comportamiento de la API) proviene de **observación de una API pública de terceros**, que no es material protegible por derecho de autor de ningún tercero.

Existe una implementación pública previa del mismo dominio (`binance-bcv-dolar`, **GPLv3**) que sirvió para *identificar* la existencia del endpoint. **No se copió ni tradujo código de ese proyecto**, y no debe hacerse: una traducción línea por línea constituiría obra derivada y arrastraría GPLv3 a este repositorio.

La licencia del proyecto lo impide. Bajo **BUSL-1.1** ([ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md)) no hay compatibilidad alguna con copyleft. Tampoco la había bajo Apache-2.0, la licencia anterior: la compatibilidad con GPL es unidireccional — se puede incorporar Apache en un proyecto GPL, pero no al revés sin relicenciar la obra completa bajo GPLv3. Como además el roadmap distribuye artefactos (imágenes GHCR/Docker Hub, plugins, app móvil), las obligaciones de copyleft se activarían al distribuir.

**Regla operativa: cualquier implementación se escribe desde esta especificación**, no leyendo código GPL.

---

## Referencias

- [ADR 0002 — Decimal precision](../decisions/0002-decimal-precision.md) — `Decimal` obligatorio, serializar como string
- [ADR 0003 — Validity rule JSONB](../decisions/0003-validity-rule-jsonb.md) — reglas declarativas
- [ADR 0006 — Table convention](../decisions/0006-table-convention.md)
- [Spec 06 — Providers](06-providers.md) — trait `ExchangeProvider`
- [Spec 13 — Domain rules](13-domain-rules.md) — motor de validez
- [Playbook — new provider](../playbooks/new-provider.md)

---

## Decisiones de implementación (2026-10-03)

- **Esquema**: `migrations/20261002040000_binance_p2p_trade_side.sql` aplica §6 tal cual (`VARCHAR(10)`, `rates_trade_side`, constraint e índices nuevos) y siembra `USDT`, `ve_binance_p2p` y `ve_dolar_promedio`.
- **Payload**: el ejemplo de §1 tiene 17 claves (la spec dice "16 campos"); se envía el ejemplo completo.
- **Filas**: se truncan defensivamente a 20 aunque la API devuelva más (sin `transAmount` vuelven 21).
- **Publicación**: `published_at` = instante de observación (segundos). Por ciclo se publican solo los lados cuyo libro cambió; si ninguno cambió → `NoChange`. `source_hash` = `{side}|{precios ordenados normalizados}`; las claves de `previous_hashes` son `USDT:buy` / `USDT:sell`.
- **Respuesta**: `RateResponse` gana `trade_side`, `median_rate`, `sample_size` (desde `raw`) y `contributing_sources`, todos omitidos cuando no aplican — el payload del BCV no cambia. Rutas: `/v1/ve/binance/usdt` (`?trade_side=buy|sell`, default `buy`; `mid` → 400) y `/history` con el mismo parámetro.
- **Sin fetch en vivo**: el provider declara `allow_live_fetch = false`; sin datos en DB la API responde 502 en vez de llamar a Binance. Cache TTL = 30 min (`cache_ttl_hint`); el scheduler invalida la cache al publicar.
- **Dólar Promedio**: `rate_service::refresh_aggregates` lo recalcula cuando BCV o Binance persisten filas nuevas (scheduler o fetch en vivo del BCV). Usa la última tasa de cada fuente; `source_hash` = `rates_id` de ambas, así que recalcular con las mismas entradas es no-op. `published_at` = la entrada más reciente **acotada a `now`**: la "fecha valor" del BCV puede estar días adelante y anclar el promedio ahí lo congelaría todo el fin de semana mientras Binance se mueve. Ruta: `/v1/ve/promedio/usd` (entrada de registry `DolarPromedioProvider`, nunca programada ni fetcheada).

## Promedio por país: membresía, alias y parámetro (2026-10-03)

- **Quién entra al promedio**: `providers.affects_average` (default `true`). El promedio de cada moneda que publica `ve_dolar_promedio` es la media de la tasa **en vigor** de todos los proveedores activos de VE marcados, excepto agregadores; un proveedor nuevo entra solo, salvo que se lo desmarque (`PUT /admin/providers/{code}/affects-average {"affects_average": false}` — recalcula en el momento). Hacen falta al menos 2 fuentes.
- **Moneda que aporta cada par**: `provider_currencies.average_currencies_id` (NULL = la propia). Binance P2P `USDT` → `USD`. Cada fuente aporta su lado `mid`, o `buy` si es un libro de órdenes.
- **`published_at` del promedio = instante del cálculo** (antes: la entrada más reciente acotada a `now`). Solo se recalcula cuando cambian sus entradas (`source_hash` = `rates_id` de las fuentes); con la regla anterior, un cambio de composición sin entrada más nueva chocaba con la clave única y se descartaba en silencio.
- **Alias**: `/v1/ve/average[/usd]` = `/v1/ve/promedio[/usd]` (`ExchangeProvider::route_aliases`).
- **`?promedio=true`** (también `avg` / `average`) en cualquier ruta de tasas del país: el listado agrega filas `{MONEDA}_AVERAGE`; una tasa individual agrega `average` con el promedio de su moneda equivalente (`/v1/ve/binance/usdt?average=true` → promedio USD). Valor inválido → 400.
- **Sin persistencia**: el promedio se calcula al vuelo con todos los proveedores no agregadores del país (no hay marcas sin DB), vía cache → fetch en vivo; misma regla de ≥ 2 fuentes. Usa la tasa **vigente** de cada fuente (BCV lee además su XLS trimestral oficial, porque la home ya muestra la tasa del lunes desde el viernes) y anuncia `next_valid_from` / `valid_until` = el primer cambio de vigencia entre sus fuentes.
- **`?next=true` en el promedio** (con o sin DB): media de la próxima tasa de cada fuente que la tenga publicada y la vigente de las demás (Binance es continuo); `previous_rate` = promedio vigente; cada fuente indica `selection: next|current` en `contributing_sources`. `404` si ninguna fuente tiene próxima tasa.

