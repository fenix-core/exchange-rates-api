# ADR de la API

Un ADR aceptado se cambia con otro ADR. La numeración es compartida con el hub: el próximo número libre está en el [índice del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/README.md), junto con los ADR comunes (0007 a 0012, 0014 y 0016 en adelante).

| ADR | Decisión |
|---|---|
| [0001](0001-stack.md) | Rust, PostgreSQL, sqlx y Redis (framework HTTP: ver 0005) |
| [0002](0002-decimal-precision.md) | `rust_decimal` y `NUMERIC(28,12)`; nunca `f64` |
| [0003](0003-validity-rule-jsonb.md) | Reglas de vigencia declarativas en JSONB |
| [0004](0004-cache-strategy.md) | TTL de cache dinámico: hasta `valid_until` |
| [0005](0005-framework-axum.md) | Axum y Tower; reemplaza a Actix-web |
| [0006](0006-table-convention.md) | Convención obligatoria de tablas |
| [0013](0013-calendar-policy-and-notification-channels.md) | Calendario por proveedor y canales de notificación |
| [0015](0015-typed-validated-config.md) | Configuración tipada y validada al arrancar; `APP_MODE` |

Decidido pero **sin construir**: OpenAPI con `utoipa` y filtros RSQL. No usarlos como si existieran.
