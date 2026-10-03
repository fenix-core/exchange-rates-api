# Spec 13 — Reglas de dominio (validity windows)

## Problema

La tasa publicada por un proveedor **no siempre vale desde el momento de su publicación**. Cada país y fuente tiene reglas distintas. **Venezuela / BCV** es un caso típico:

- **Lunes a viernes 16:00 (hora VE)**: BCV publica cada día hábil la tasa para que esté vigente **el siguiente día hábil a partir de las 08:00**, hasta la próxima publicación.
- La publicación del **viernes 16:00** cubre **lunes 08:00** en adelante — sábados y domingos se saltean por construcción al referenciar `dow: "MON"`.
- Si un día hábil intermedio es feriado, `valid_from` se desplaza al siguiente día hábil (`holiday_behavior: shift_forward`).

Otros casos similares:
- Argentina BCRA publica diario hábil 13:00 ART; tasa vale ese mismo día hábil.
- Costa Rica BCR publica diario 16:00 CR; tasa vale el día siguiente hábil.
- Bolivia BCB tasa fija por períodos largos.

**No queremos hardcodear esto.** Necesitamos un motor declarativo que interprete reglas almacenadas en `providers.validity_rule` (JSONB).

## Schema declarativo

`providers.validity_rule` es un JSONB con esta forma:

```json
{
  "type": "publish_for_window",
  "timezone": "America/Caracas",
  "publish_windows": [
    {
      "publish_at": {"dow": "MON", "at": "16:00"},
      "valid_from": {"dow": "TUE", "at": "08:00"},
      "valid_until": {"next_publish": true}
    },
    {
      "publish_at": {"dow": "TUE", "at": "16:00"},
      "valid_from": {"dow": "WED", "at": "08:00"},
      "valid_until": {"next_publish": true}
    },
    {
      "publish_at": {"dow": "WED", "at": "16:00"},
      "valid_from": {"dow": "THU", "at": "08:00"},
      "valid_until": {"next_publish": true}
    },
    {
      "publish_at": {"dow": "THU", "at": "16:00"},
      "valid_from": {"dow": "FRI", "at": "08:00"},
      "valid_until": {"next_publish": true}
    },
    {
      "publish_at": {"dow": "FRI", "at": "16:00"},
      "valid_from": {"dow": "MON", "at": "08:00"},
      "valid_until": {"next_publish": true}
    }
  ],
  "holidays_calendar": "VE",
  "holiday_behavior": "shift_forward"
}
```

### Campos

| Campo | Tipo | Descripción |
|---|---|---|
| `type` | enum | `immediate`, `next_business_day`, `publish_for_window`, `fixed_period`, `intraday` |
| `timezone` | IANA tz | Timezone de referencia para todas las horas |
| `publish_windows[]` | array | Reglas; se elige la cuyo `publish_at` matchee el `published_at` |
| `publish_windows[].publish_at` | DowAt | Cuándo se espera la publicación (matching) |
| `publish_windows[].valid_from` | DowAt o offset | Cuándo empieza la vigencia |
| `publish_windows[].valid_until` | DowAt o `{next_publish:true}` | Cuándo termina (opcional) |
| `holidays_calendar` | string | Código del calendario en `holidays` |
| `holiday_behavior` | enum | `shift_forward`, `shift_backward`, `skip` |

### `DowAt`

```json
{"dow": "THU", "at": "16:00"}
```

`dow` ∈ `MON,TUE,WED,THU,FRI,SAT,SUN`. `at` en formato `HH:MM` o `HH:MM:SS`.

Alternativa con offset relativo:

```json
{"days_after_publish": 1, "at": "08:00"}
```

## Tipos de regla

### `immediate`

Tasa vale desde `published_at` hasta la próxima publicación. Default si no hay regla.

```json
{"type": "immediate", "timezone": "UTC"}
```

Es también la regla correcta para **mercados continuos 24/7 muestreados por polling** (P2P, exchanges): no existe "horario de publicación", cada lectura supersede a la anterior. Ver [§ Venezuela Binance P2P](#venezuela-binance-p2p-usdt) y la nota de contraste en [`intraday`](#intraday).

### `next_business_day`

Tasa publicada hoy vale el siguiente día hábil. Útil para BCR Costa Rica.

```json
{
  "type": "next_business_day",
  "timezone": "America/Costa_Rica",
  "valid_from_at": "00:00",
  "valid_until_at": "23:59:59",
  "holidays_calendar": "CR"
}
```

### `publish_for_window`

El caso VE. Múltiples ventanas posibles según el día/hora de publicación.

### `value_date`

La fuente informa explícitamente la fecha desde la que rige su tasa (su "fecha valor"). El provider la guarda como `published_at` (00:00 local) y la regla fija `valid_from` = esa fecha a `valid_from_at` (default `00:00`) en `timezone`. `valid_until` = `NULL` (hasta que rija la siguiente). La fuente ya saltea fines de semana y feriados al elegir la fecha, así que la regla no consulta `holidays`. Ejemplo: BCV.

```json
{ "type": "value_date", "timezone": "America/Caracas", "valid_from_at": "08:00" }
```

### `intraday`

Múltiples publicaciones intra-día en días hábiles. Caso histórico de los referentes
parallel-market venezolanos (Dólar Paralelo, Dólar Today) que publicaban 9am y 5pm
de lunes a viernes excluyendo feriados. Modelo aplicable a casas de cambio u otros
providers que reporten en **horarios discretos y conocidos**.

> **No usar `intraday` para mercados continuos.** La regla asume slots discretos
> (`publish_times`) y días hábiles. Una fuente 24/7 muestreada por polling —Binance P2P,
> cualquier exchange— no tiene horario de publicación: modelarla acá obligaría a inventar
> 48 slots artificiales y `business_days` de 7 días. Para esos casos la regla correcta es
> [`immediate`](#immediate).

```json
{
  "type": "intraday",
  "timezone": "America/Caracas",
  "publish_times": ["09:00", "17:00"],
  "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
  "rolloff": "next_publish_or_eod",
  "holidays_calendar": "VE",
  "holiday_behavior": "skip"
}
```

**Campos específicos** (`timezone`, `holidays_calendar`, `holiday_behavior` ya descritos arriba):

| Campo | Tipo | Descripción |
|---|---|---|
| `publish_times` | `["HH:MM", …]` | Horas locales de publicación. El motor las ordena internamente; orden literal en el JSON no importa. |
| `business_days` | `["MON", …, "FRI"]` | DOW válidos para publicar. Sábado/domingo se descartan automáticamente si no están listados. |
| `rolloff` | enum | `next_publish_or_eod`: la última publicación del día queda vigente hasta la próxima publicación (cubre noche y fin de semana). `next_publish`: estrictamente hasta el próximo slot — no hay rate vigente fuera de horario. |

**Cálculo de `ValidityWindow`:**

- `valid_from` = `published_at` exacto.
- `valid_until` = próximo slot del día actual en `publish_times`.
- Si la publicación es la última del día → primer slot del siguiente `business_day` (saltando feriados según `holiday_behavior`).
- Si `rolloff = next_publish` y la publicación es la última del día → `valid_until` igual; los consumidores ven `None` (no hay tasa vigente) fuera de horario hasta el próximo publish.

**Ejemplo de validez calculada** (zona `America/Caracas`):

| Publicación | `valid_from` | `valid_until` (`next_publish_or_eod`) |
|---|---|---|
| Lunes 09:00 | 09:00 lun | 17:00 lun |
| Lunes 17:00 | 17:00 lun | 09:00 mar |
| Viernes 17:00 | 17:00 vie | 09:00 **lun siguiente** (salta fin de semana) |
| Si lun es feriado VE | — | 09:00 **mar siguiente** (skip por `holiday_behavior`) |

### `fixed_period`

Tasa vale por X días o hasta una fecha específica. Útil para Bolivia, Cuba con tasas fijas.

```json
{
  "type": "fixed_period",
  "timezone": "America/La_Paz",
  "duration_days": 30
}
```

## Implementación del motor

`src/providers/validity.rs`:

```rust
use chrono::{DateTime, Utc, Weekday, NaiveTime, TimeZone};
use chrono_tz::Tz;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ValidityRule {
    Immediate(ImmediateRule),
    NextBusinessDay(NextBusinessDayRule),
    PublishForWindow(PublishForWindowRule),
    FixedPeriod(FixedPeriodRule),
    Intraday(IntradayRule),
}

pub struct ValidityWindow {
    pub valid_from: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
}

impl ValidityRule {
    pub fn compute_window(
        &self,
        published_at: DateTime<Utc>,
        holidays: &HolidaysCalendar,
    ) -> ValidityWindow {
        match self {
            ValidityRule::Immediate(_) => ValidityWindow {
                valid_from: published_at,
                valid_until: None,
            },
            ValidityRule::NextBusinessDay(r) => {
                let local = r.tz().from_utc_datetime(&published_at.naive_utc());
                let mut next = local.date_naive().succ_opt().unwrap();
                while holidays.is_holiday(next) || is_weekend(next) {
                    next = next.succ_opt().unwrap();
                }
                let from = r.tz().from_local_datetime(&next.and_time(r.valid_from_at)).unwrap();
                let until = r.tz().from_local_datetime(&next.and_time(r.valid_until_at)).unwrap();
                ValidityWindow {
                    valid_from: from.with_timezone(&Utc),
                    valid_until: Some(until.with_timezone(&Utc)),
                }
            }
            ValidityRule::PublishForWindow(r) => {
                let local = r.tz().from_utc_datetime(&published_at.naive_utc());
                let weekday = local.weekday();
                let time = local.time();
                let window = r.publish_windows.iter()
                    .find(|w| w.publish_at.matches(weekday, time))
                    .expect("no matching publish window for published_at");
                window.compute(local, &r.tz(), holidays)
            }
            ValidityRule::FixedPeriod(r) => ValidityWindow {
                valid_from: published_at,
                valid_until: Some(published_at + chrono::Duration::days(r.duration_days)),
            },
        }
    }
}
```

## Casos especiales: feriados

Si dentro de la ventana `valid_from..valid_until` hay un feriado, el comportamiento depende de `holiday_behavior`:

- `shift_forward`: extiende `valid_until` al siguiente día hábil.
- `shift_backward`: corta `valid_until` al día hábil anterior (raro).
- `skip`: no aplica — el feriado simplemente está dentro de la ventana, la tasa sigue vigente.

Para Venezuela (BCV) la convención es **`shift_forward`**: si el día hábil siguiente a una publicación cae en feriado, `valid_from` se desplaza al siguiente día hábil. Ejemplo: BCV publica el viernes 16:00 para que la tasa rija desde el lunes 08:00; si el lunes es feriado venezolano, la nueva tasa entra en vigor el martes 08:00 y la tasa anterior (la del jueves 16:00, que naturalmente cerraría el viernes 08:00 → próxima publicación) cubre el feriado.

## Ejemplos completos por país

### Venezuela BCV

BCV publica cada día hábil (L-V) cerca de las 16:00 hora Caracas la tasa que rige **el siguiente día hábil desde las 08:00** hasta que entre la siguiente. Ejemplo: lo publicado el martes 16:00 rige el miércoles 08:00; lo publicado el viernes 16:00 rige el lunes 08:00 (los fines de semana y feriados siguen con la tasa del viernes, aunque por ley se puede usar ya la próxima publicada en días no hábiles).

La página del BCV informa directamente la **fecha valor** (el día desde el que rige), así que no hace falta deducirla de la hora de publicación: el provider guarda esa fecha (00:00 Caracas) como `published_at` y la regla `value_date` la convierte en `valid_from` (2026-10-03, migración `20261003000000_bcv_value_date_and_retry.sql`):

```json
{
  "type": "value_date",
  "timezone": "America/Caracas",
  "valid_from_at": "08:00"
}
```

`valid_until` queda abierto: se deriva al leer, como el `valid_from` de la siguiente tasa publicada.

Desde ADR 0013 (`providers.calendar_policy` con `source_date: "value_date"`, `publish_time: "16:00"`), al persistir se guarda como `published_at` la **publicación real**: día hábil anterior a la fecha valor (L-V, sin feriados VE) a las 16:00. La regla `value_date` se evalúa sobre la fecha reportada por la fuente, así que `valid_from` no cambia. Las filas previas se recalcularon en la migración `20261003010000_provider_calendar_policy.sql`. La API sirve por defecto la tasa **en vigor** y, con `?next=true`, la próxima ya publicada (ver spec 04).

> Historial: el seed original usaba `publish_for_window` con 5 ventanas (L-V 16:00 → siguiente hábil 08:00). Como lo que se almacena es la fecha valor y no la hora real de publicación, esa regla nunca matcheaba y caía a `immediate` con un warning por moneda en cada fetch/import. El tipo `publish_for_window` sigue disponible para fuentes que sí exponen la hora de publicación.

### Venezuela Dólar Paralelo (histórico)

Modelo aplicable a Dólar Paralelo y Dólar Today (descontinuados). Publicaban 9am
y 5pm L-V excluyendo feriados venezolanos. La regla `intraday` se reutiliza para
cualquier provider futuro con el mismo patrón.

```json
{
  "type": "intraday",
  "timezone": "America/Caracas",
  "publish_times": ["09:00", "17:00"],
  "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
  "rolloff": "next_publish_or_eod",
  "holidays_calendar": "VE",
  "holiday_behavior": "skip"
}
```

### Venezuela Binance P2P (USDT)

Dólar paralelo **actual**. A diferencia del Dólar Paralelo histórico de arriba, Binance P2P
es un **mercado continuo 24/7 sin horario de publicación**: se muestrea por polling cada
30 minutos y cada lectura supersede a la anterior. Por eso la regla es `immediate` y **no**
`intraday` — no hay slots que declarar, ni días hábiles, ni feriados que aplicar (el mercado
opera igual el 1 de enero).

```json
{
  "type": "immediate",
  "timezone": "America/Caracas"
}
```

`valid_from = published_at`; `valid_until = NULL` hasta la siguiente publicación. Se emiten
dos series independientes por `trade_side` (`buy` / `sell`) que **nunca se promedian entre sí**.
Detalle completo en [spec 15](15-provider-binance-p2p.md).

### Argentina BCRA

```json
{
  "type": "immediate",
  "timezone": "America/Argentina/Buenos_Aires",
  "holidays_calendar": "AR"
}
```

### Costa Rica BCR

```json
{
  "type": "next_business_day",
  "timezone": "America/Costa_Rica",
  "valid_from_at": "00:00",
  "valid_until_at": "23:59:59",
  "holidays_calendar": "CR"
}
```

### Bolivia BCB

```json
{
  "type": "fixed_period",
  "timezone": "America/La_Paz",
  "duration_days": 30
}
```

## Tests críticos

- Publicación jueves 16:00 VE → `valid_from` = viernes 00:00 VE en UTC = `04:00 UTC`.
- Publicación viernes 16:00 VE en semana con lunes feriado → `valid_from` = lunes 08:00 VE, `valid_until` extendido al martes 07:59.
- Publicación inesperada miércoles 10:00 VE (corrección manual) → no matchea ningún window → fallback a `immediate`.
- Cambio de horario verano/invierno → resolver con `chrono-tz` correctamente (UTC offset cambia).

## Referencias

- ADR de la decisión: [`decisions/0003-validity-rule-jsonb.md`](../decisions/0003-validity-rule-jsonb.md).
- Uso por scheduler: [`07-scheduler.md`](07-scheduler.md).
- Uso por importer: [`08-importer.md`](08-importer.md).
