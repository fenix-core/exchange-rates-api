# ADR 0013 — Política de calendario por proveedor y canales de notificación a consumidores

- **Status:** Aceptado (2026-10-03)
- **Fecha:** 2026-10-03
- **Relacionado:** [ADR 0003](0003-validity-rule-jsonb.md) (validity_rule JSONB), [spec 07](../specs/07-scheduler.md), [spec 11](../specs/11-webhooks.md), [spec 13](../specs/13-domain-rules.md), PR #57 (tasa vigente vs `?next=true`)

## Contexto

### 1. Dos fechas distintas por tasa

Cada publicación tiene **dos instantes** que en la mayoría de las fuentes coinciden y en el BCV no:

| Fuente | Fecha de publicación ("operación") | Fecha de vigencia ("valor") |
|---|---|---|
| BCV | martes 16:00 | miércoles 08:00 |
| BCV | viernes 16:00 | lunes 08:00 (sáb/dom/feriado siguen con la del viernes) |
| BCRA A3500, Banxico FIX | día D (~15:00 / ~12:00) | día D (inmediata) |
| Banrep TRM | viernes | sábado 00:00 → lunes (vigencia explícita en la fuente) |
| Binance P2P | cada poll | inmediata |

Desde #57 la API expone `valid_from` correcto (regla `value_date`) y sirve la tasa en vigor por defecto. Pero para el BCV, `published_at` (y `timestamp` en la respuesta) sigue guardando la **fecha valor**: no existe la fecha de operación real.

### 2. El scheduler no conoce el calendario

Lo configurable hoy por proveedor: `schedule_cron` (días/horas en la zona del país), `retry_policy` (intentos, espera, backoff, jitter, `retry_on_no_change`) y `validity_rule`. **No** hay forma de saltar feriados ni fechas puntuales: un feriado el job del BCV corre, recibe lo ya guardado y reintenta 7 veces. La tabla `holidays` existe (VE 2025-2027) pero solo la usa el motor de vigencia.

### 3. Cómo consume hoy el ERP propio (optibienestar-360)

Revisado en `optibienestar-360-backend` (`modules/exchangerate`, `V85__exchange_rates.sql`, `V93__exchange_rate_ingestion.sql`) y `centro-optico-vicente` (ADR 0015 + plan del conversor):

- **Polling** `GET /v1/ve/bcv/{usd,eur}` con un job `FETCH_EXCHANGE_RATES` a las **17:30 L-V**.
- Interpreta `timestamp` como **fecha valor** y **re-deriva** `valid_from` (fecha valor 08:00 Caracas) y `operation_date` (día hábil anterior) con su propio `BusinessDayCalculator` y su propia tabla `holidays` (con recurrencia anual y alcance país/estado/ciudad). Esa tabla tiene deuda operativa: Semana Santa se carga a mano cada año.
- Idempotencia por `(base, quote, operation_date)`; fallback manual si la API cae.

Consecuencias: (a) la lógica de calendario está **duplicada en cada consumidor**; (b) si el BCV publica después de las 17:30, el ERP no se entera hasta el día siguiente; (c) cualquier cambio de semántica de `timestamp` rompe al ERP.

### 4. Roadmap de consumidores

1. ERPs/sistemas administrativos propios (hoy).
2. Web con calculadoras (Fase 2).
3. App móvil (Fase 3).
4. Plugins e-commerce: WordPress/WooCommerce, PrestaShop, Shopify, Magento… (PHP/JS, hosting compartido, cron de WP).
5. Plugins para ERPs de terceros: Odoo, ADempiere/iDempiere, ERPNext, Galac, Confía, Valery… (muchos on-premise, sin endpoint público).

Volumen de eventos: **bajo** (bancos centrales ~1/día por moneda; Binance 2 lados cada 30 min). Lo que importa no es el throughput, es **avisar a tiempo** y que cada tipo de cliente pueda recibirlo con la tecnología que tiene.

## Decisión

### A. Política de calendario por proveedor (`providers.calendar_policy`, JSONB)

Una sola definición del calendario de cada fuente, usada por el scheduler, el motor de vigencia y la derivación de fechas:

```jsonc
{
  "timezone": "America/Caracas",
  "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
  "holidays_calendar": "VE",        // filas de `holidays` del país
  "skip_holidays": true,            // el scheduler no dispara en feriados
  "skip_dates": ["2026-12-31"],     // fechas puntuales sin publicación (decretos)
  "extra_business_dates": [],       // excepciones: días que sí publica
  "publish_time": "16:00",          // hora nominal de publicación
  "source_date": "value_date"       // "publication" (default) | "value_date": qué fecha informa la fuente
}
```

- **Scheduler**: antes de cada tick, si la fecha local no es hábil (fin de semana, feriado, `skip_dates`) se salta sin llamar a la fuente y se registra el salto (log + métrica, sin fila de intento fallido). Binance: `business_days` = los 7 días, `skip_holidays: false`.
- **Dos fechas por tasa** (sin cambiar el esquema: `published_at` + `valid_from`):
  - `source_date = "publication"` (BCRA, Banxico, Binance): `published_at` = lo que da la fuente; `valid_from` según `validity_rule` (normalmente `immediate`).
  - `source_date = "value_date"` (BCV): la fuente da la fecha valor ⇒ `valid_from` = fecha valor + hora (`validity_rule`), y `published_at` = **día hábil anterior** a la fecha valor (según este calendario) a `publish_time`. El histórico XLS del BCV trae además "Fecha Operación" explícita (celda B5) y se usa directamente.
  - Migración de datos para recalcular `published_at` de las filas BCV existentes (clave de dedup determinística).
- **Contrato de API (sin romper `/v1`)**: se agregan `published_at` (operación) y `value_date` (fecha local de vigencia) junto a `valid_from` / `valid_until` / `next_valid_from` (#57). **`timestamp` mantiene su significado actual (fecha valor del BCV)** y se marca como deprecado en la documentación, porque el ERP lo interpreta así. Un cambio de semántica de `timestamp` queda para `/v2`.
- **Feriados como servicio**: `GET /v1/{country}/holidays?year=` para que los consumidores dejen de mantener su propia tabla. Se evaluará adoptar la recurrencia anual del modelo del ERP (`is_recurring`/`recurrence_type`), que evita recargar cada año los feriados fijos.

Con esto el ERP puede eliminar el cálculo propio para tasas: lee `published_at` (su `operation_date`) y `valid_from` tal cual.

### B. Canales de notificación — evaluación

| Canal | Qué es | A favor | En contra | Encaja con |
|---|---|---|---|---|
| **REST + GET condicional** (ETag / `Last-Modified` / `Cache-Control` hasta el próximo cambio de vigencia) | Polling barato: `304 Not Modified` si nada cambió | Cero infraestructura; funciona en cualquier stack (PHP en hosting compartido, ERPs on-prem, cron de WordPress); ya sabemos cuándo cambia la respuesta (`next_valid_from`) | Latencia = intervalo de polling | **Todos** (base obligatoria) |
| **Webhooks** (HTTP POST firmado HMAC, reintentos, log de entregas — spec 11) | Push servidor→servidor | Estándar B2B; el consumidor no hace nada hasta que hay evento; trivial de consumir en Spring, Odoo, ERPNext, Shopify app | El consumidor necesita un endpoint HTTPS público (muchos on-prem no lo tienen); gestión de reintentos/secretos | ERP propio, ERPs de terceros con URL pública, Shopify/WooCommerce en hosting público |
| **SSE** (Server-Sent Events) | Stream unidireccional sobre HTTP | Nativo en navegadores (`EventSource`, reconexión con `Last-Event-ID`); Axum lo trae; pasa por NPM/Traefik (desactivar buffering) | Una conexión abierta por cliente; con 2 réplicas requiere fan-out (Redis pub/sub) | Web con calculadoras (Fase 2), paneles internos |
| **WebSocket** | Canal bidireccional | Baja latencia, bidireccional | Innecesario para datos de un solo sentido; upgrade de proxy, heartbeats, auth por conexión, más código | Solo si aparece un caso bidireccional (chat, trading). **No ahora** |
| **Push móvil** (FCM, APNs) | Notificación al dispositivo aunque la app esté cerrada | Es lo que realmente necesita la app ("el BCV publicó la del lunes"); FCM sin costo; topics por proveedor | Cuenta Apple Developer para APNs (ya necesaria para publicar la app) | App móvil (Fase 3) |
| **gRPC** (+ server streaming) | RPC binario con contrato protobuf | Eficiente, tipado, streaming | Navegador necesita grpc-web + proxy; soporte pobre en PHP/plugins; mantener un segundo contrato además de REST/OpenAPI | Solo B2B de alto volumen. **No ahora** |
| **WebRTC** | Comunicación P2P de medios/datos | — | No aplica: no hay pares ni medios | **Descartado** |
| **Kafka / RabbitMQ / NATS / MQTT** | Broker de mensajes | Desacople y replay a gran escala | Operación pesada en un VPS único (Kafka: RAM/JVM); exponer un broker a terceros es una superficie de seguridad y soporte enorme; el volumen no lo justifica | Integración interna a futuro. **No ahora**: interno con outbox + Redis (ya existe) |

**Arquitectura de eventos (interna, una sola fuente de verdad):**

1. `rate_service` escribe, en la misma transacción que la tasa, una fila en una tabla **outbox** `domain_events` (ADR 0006).
2. Eventos:
   - `rate.published`: nueva tasa almacenada (incluye `published_at`, `valid_from`).
   - `rate.effective`: una tasa publicada **entra en vigencia** (BCV lunes 08:00). La agenda el scheduler al persistir una tasa con `valid_from` futuro.
   - `provider.fetch_failed`: se agotaron los reintentos.
3. Un despachador (con el lock distribuido existente, para correr una sola vez entre réplicas) reparte a cada canal: webhooks y fan-out por Redis pub/sub hacia los streams SSE de cada réplica; más adelante FCM.
4. Garantía *at-least-once* + `event_id` estable ⇒ los consumidores deduplican (el ERP ya es idempotente por `operation_date`).

**Política de canales: global por defecto, sobrescribible por proveedor (revisión 2026-10-03):**

Un evento puede salir **por varios canales a la vez**. Qué canales se usan se decide en tres niveles; el primero que defina un valor gana:

1. **Proveedor** — `providers.notification_policy` (JSONB, `NULL` = hereda).
2. **Global** — una única política por defecto (`notification_settings`, fila `global`).
3. **Disponibilidad del despliegue** — un canal solo se usa si está implementado y configurado en esta instancia (p. ej. push solo con credenciales FCM). Siempre se intersecta, no se puede sobrescribir.

```jsonc
// Global (default para todos los proveedores)
{ "channels": ["webhook", "sse"], "events": ["rate.published", "rate.effective", "provider.fetch_failed"] }

// ve_bcv — sobrescribe: además push móvil
{ "channels": ["webhook", "sse", "push"] }

// ve_binance_p2p — sobrescribe: publica cada 30 min, solo SSE (sin ruido de webhooks)
{ "channels": ["sse"], "events": ["rate.published"] }

// Proveedor sin notificaciones
{ "channels": [] }
```

Reglas:

- **Sobrescritura por campo**: si el proveedor define `channels`, reemplaza la lista global entera (no se mezcla); lo mismo con `events`. Un campo ausente se hereda del global. `NULL` o `{}` = hereda todo.
- **Canal efectivo** = (lista del proveedor, si no la del global) ∩ canales disponibles en el despliegue. Nombres desconocidos se ignoran con warning; `[]` desactiva explícitamente.
- **Polling con REST condicional no es un canal**: siempre está disponible y no se configura.
- **Independencia entre canales**: el despachador entrega a cada canal efectivo por separado; un fallo en uno (webhook caído) no bloquea ni reintenta los demás, y cada canal tiene su propio registro de entregas.
- **Dos filtros en serie**: la política del servidor decide si un evento sale por un canal para ese proveedor; después cada suscriptor (una URL de webhook, un stream SSE, un topic push) filtra por proveedor y evento lo que quiere recibir.
- **Administración**: `GET/PUT /admin/notification-policy` (global), `GET/PUT/DELETE /admin/providers/{code}/notification-policy` (`DELETE` = volver a heredar), y `GET /admin/providers/{code}/notification-policy/effective` para ver el resultado resuelto.

### B2. Canales de difusión (revisión 2026-10-03)

Además de los canales de **integración** (máquina a máquina: webhook, SSE, push), se suman canales de **difusión** hacia personas: comunidades, equipos y administradores. Comparten el mismo bus de eventos y la misma política global/por proveedor; lo que cambia es el destino y el formato (mensaje legible y localizado, p. ej. *"BCV publicó USD 871,37 Bs., vigente desde el lun 05/10 08:00 (+0,55 %)"*).

| Canal | Familia | Costo / ADR 0007 | Encaje | Veredicto |
|---|---|---|---|---|
| **Web Push** (VAPID, navegador) | integración | Gratis, estándar abierto | Calculadora web: avisar sin tener la pestaña abierta | ✅ con la web (Fase 2) |
| **Push móvil FCM** | integración | Gratis (Android e iOS vía APNs) | App (Fase 3) | ✅ Fase 3; iOS requiere la cuenta Apple Developer (USD 99/año), que hace falta igual para publicar la app → decisión de Fase 3 |
| **Telegram** (Bot API) | difusión | Gratis, sin cuota mensual | Canales/grupos de tasas muy usados en VE; alertas a admins | ✅ prioridad alta |
| **Discord** (webhooks) | difusión | Gratis | Comunidades, alertas internas | ✅ prioridad alta (trivial) |
| **Slack** (incoming webhooks) | difusión | Gratis en workspaces free | Equipos B2B / clientes ERP | ✅ junto con Discord |
| **Email** (SMTP genérico) | difusión | El código habla SMTP (OSS); el proveedor es una elección operativa (servidor propio o free tier permanente) | Alertas a admins (`provider.fetch_failed`), resumen diario para clientes | ✅ con resumen/digest, no un correo por tasa |
| **Mastodon / Bluesky** | difusión | APIs gratis | Difusión pública en redes | 🟡 opcional, bajo costo |
| **X (Twitter)** | difusión | API de pago | — | ❌ ADR 0007 |
| **WhatsApp** (Business Cloud API) | difusión | Cobro por conversación/plantilla; los *Channels* no tienen API de publicación; las librerías no oficiales violan los ToS | Muy usado en VE, pero el broadcast es de pago | ❌ hoy (ADR 0007); reevaluar con una enmienda si hay ingresos que lo paguen |
| **SMS** | difusión | Cobro por mensaje | — | ❌ ADR 0007 |
| **Microsoft Teams** | difusión | Webhooks vía Workflows (gratis con M365) | B2B corporativo | 🟡 si un cliente lo pide |
| **RSS / Atom** | *pull* | Gratis | Lectores, WordPress (importadores de feeds), bots de terceros | ✅ como el REST condicional: siempre disponible, no es un canal configurable |

**Modelo de destinos para difusión:** cada canal de difusión tiene **destinos** dados de alta por un admin (`notification_destinations`: canal, nombre, credencial/URL cifrada — token de bot, `chat_id`, URL de webhook de Discord/Slack, lista de correos —, filtros de proveedor/evento, idioma, `is_active`). Por destino:

- **Plantilla** por canal y evento (Markdown de Telegram, embeds de Discord, HTML/texto de email), con números formateados según el país (`871,37 Bs.`).
- **Anti-ruido** (`throttle`): como mucho N mensajes por ventana y umbral opcional de variación mínima. Binance publica cada 30 min; difundir cada tick sería spam. Esto se suma a la política por proveedor (p. ej. Binance solo por SSE).
- **Resumen** (`digest`): en email, un resumen diario o semanal en lugar de un mensaje por evento.

La política global/por proveedor (sección anterior) lista estos canales con los mismos nombres (`telegram`, `discord`, `slack`, `email`, `web_push`, `push`…); un canal sin destinos activos o sin credenciales en el despliegue queda fuera del conjunto efectivo.

### C. Qué implementar y cuándo

| Etapa | Entregable | Para quién |
|---|---|---|
| **1 (ahora, Fase 1.5)** | `calendar_policy` + skip de feriados/fechas en el scheduler; `published_at` real del BCV + `value_date` en la respuesta; `GET /v1/{country}/holidays`; ETag / `Cache-Control` / 304 | ERP propio, todos los consumidores |
| **2** | Outbox `domain_events` + `rate.published` / `rate.effective` / `provider.fetch_failed` + **política de canales global/por proveedor** + **webhooks** (suscripciones dadas de alta por admin, firma HMAC, reintentos, log) — spec 11 sin la parte self-service | ERP propio (deja de depender del cron de las 17:30) |
| **3 (Fase 2 web)** | **SSE** `GET /v1/events?provider=ve_bcv,ve_binance_p2p` — implementado con fan-out leyendo el outbox desde cada réplica, sin Redis pub/sub | Web con calculadoras |
| **4 (Fase 3 app)** | **Push FCM/APNs** por topic de proveedor | App móvil |
| **5 (Fase 4+)** | Webhooks self-service por API key (spec 11 completo); plugins e-commerce y ERPs de terceros con REST condicional + webhooks opcionales; OpenAPI + SDKs | Plugins y ERPs de terceros |
| **2b** | **Telegram, Discord, Slack** (destinos admin, plantillas, anti-ruido) + **email** para alertas a admins (`provider.fetch_failed`) y resumen diario; **feed RSS/Atom** | Comunidad VE, admins, equipos de clientes |
| **No planificado** | WebSocket, gRPC, WebRTC, broker externo (Kafka/RabbitMQ/NATS/MQTT); **WhatsApp, SMS, X** (cobro por mensaje/API paga — ADR 0007) | Reevaluar con un caso concreto; para los pagos, enmienda del ADR 0007 cuando haya ingresos que los cubran |

## Consecuencias

### Positivas

- Un solo lugar define el calendario de cada fuente; los consumidores dejan de reimplementarlo (y de mantener Semana Santa a mano).
- El scheduler deja de golpear fuentes en días sin publicación.
- Cada segmento del roadmap tiene un canal adecuado a su tecnología, sin infraestructura nueva paga (ADR 0007): REST condicional y webhooks sirven también a PHP en hosting compartido y a ERPs on-prem.
- `rate.effective` resuelve el caso "lunes 08:00" para clientes que no pueden razonar sobre vigencias.

### Negativas / a mitigar

- `timestamp` queda con semántica histórica (fecha valor del BCV) hasta `/v2`: documentarlo y marcarlo deprecado.
- Migración de `published_at` del BCV: cambia la clave de dedup de filas existentes. Hacerla determinística y testeada contra el histórico importado.
- Webhooks y SSE agregan estado operativo (suscripciones, secretos, conexiones abiertas, fan-out entre réplicas).
- Push móvil depende de Google/Apple (free tier / cuenta de developer ya requerida).

## Alternativas consideradas

- **Dejar que cada consumidor calcule el calendario** (estado actual del ERP): descartada, porque duplica la lógica y se rompe de forma distinta en cada consumidor.
- **Exponer un broker (Kafka/RabbitMQ) a clientes**: descartada para este volumen y este perfil de clientes.
- **WebSocket en vez de SSE para la web**: sin beneficio para datos unidireccionales y con más complejidad.
- **Cambiar ya la semántica de `timestamp`**: descartada, porque rompe al ERP en producción.

## Tareas derivadas

- [x] Etapa 1 (2026-10-03, #59): migración `calendar_policy` + seeds por proveedor; skip en el scheduler; derivación de `published_at` para `source_date = value_date`; migración de datos BCV; campos `published_at` / `value_date` en `RateResponse`; `GET /v1/{country}/holidays`; ETag / 304.
- [x] Etapa 2 (2026-10-03): outbox `domain_events`; despachador; política de canales (`notification_settings` global + `providers.notification_policy` con herencia y sobrescritura, endpoints admin y vista efectiva); webhooks admin (spec 11 reducido).
- [ ] ERP optibienestar-360: consumir `published_at` / `valid_from` y retirar el `BusinessDayCalculator` del flujo de tasas; suscribirse a webhooks cuando estén.
- [ ] Etapa 2b: `notification_destinations` + plantillas + anti-ruido; Telegram, Discord, Slack; email (alertas + resumen); feed RSS/Atom.
- [x] Etapa 5, parte self-service (2026-12-20, #76): `/me/webhooks` por usuario autenticado, con tope por usuario y protección SSRF (spec 11).
- [x] Etapa 3 (2026-12-22, #77): SSE `GET /v1/events` con filtros, replay por `Last-Event-ID` y límites de conexiones (spec 11). En vez del fan-out por Redis pub/sub, cada réplica lee del outbox los eventos marcados `streamable`: sin infraestructura nueva, funciona con caché en memoria y el replay usa la misma consulta.
- [ ] Etapas 3-5 restantes: Web Push con la web; FCM con la app; plugins, OpenAPI y SDKs.
