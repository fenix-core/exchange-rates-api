# ADR 0001 — Stack tecnológico

> ADR = **Architectural Decision Record**. Documento inmutable que registra una decisión arquitectónica del proyecto y su rationale. Ver [`.ai/decisions/`](../decisions/) para la lista completa.

- **Status:** Aceptado
- **Fecha:** 2026-05-02
- **Decisión por:** Edwin (owner del proyecto)

## Contexto

Necesitamos elegir lenguaje, framework HTTP, base de datos, cache y librería de programación de tareas para construir un SaaS de tasas de cambio multi-país con:

- Alto throughput (5k+ req/s en endpoints cacheados).
- Latencia sub-50ms en endpoints calientes.
- Background jobs robustos (scheduler con retries por proveedor).
- Datos financieros que **no admiten errores de redondeo**.
- Persistencia histórica de años de datos.
- Equipo pequeño (solo dev) — la complejidad operacional importa.

## Decisión

| Capa | Tecnología | Razón |
|---|---|---|
| Lenguaje | **Rust 2021** | Performance + garantías de tipos + cero runtime. Excelente para servicios que corren 24/7 con bajo consumo. |
| Web framework | **Actix-web 4** | Maduro, alto throughput, async nativo, ya está adoptado en el repo. Alternativa Axum sería igualmente válida pero el switch no aporta valor. |
| Async runtime | **Tokio 1.x** (full features) | De facto en Rust async. Compatible con todo el ecosistema relevante. |
| ORM / SQL | **sqlx 0.8** (postgres + rustls) | Queries verificadas en compile-time, async nativo, sin DSL. Migraciones simples. Diesel es válido pero el DSL agrega fricción para queries complejas (history endpoint). |
| DB | **PostgreSQL 16** | Tipos avanzados (JSONB, NUMERIC alta precisión, arrays, enums), índices ricos, FOR UPDATE SKIP LOCKED para webhook workers. Maduro y soportado por todo cloud. |
| Cache | **Redis 7** | Estándar para cache + locks distribuidos + INCR atómico (quotas). Clusterable cuando crezca. |
| Scheduler | **tokio-cron-scheduler** | Cron syntax familiar, async, integra naturalmente con Tokio. Alternativa más simple que Apache Airflow para nuestro caso. |
| Decimal | **rust_decimal** | Obligatorio para money. Ver [0002-decimal-precision.md](0002-decimal-precision.md). |
| HTTP client | **reqwest 0.12** (rustls) | Estándar de facto en Rust async. Ya en repo. |
| Scraping | **scraper 0.23** | CSS selectors sobre HTML parseado. Suficiente para fuentes HTML; APIs JSON usan serde directamente. |
| Auth | **jsonwebtoken** + **argon2** | JWT estándar HS256; argon2id es la recomendación OWASP 2026. |
| Pagos | **stripe-rust** + cliente custom **MercadoPago** | Stripe global; MercadoPago para LATAM/VE. |

## Alternativas consideradas

### Lenguaje
- **Go:** ergonomía mejor para devs nuevos, pero menos type-safety. Decimal handling más manual.
- **Node/TypeScript:** ecosistema maduro pero footprint runtime mayor, menos performance para fetching paralelo masivo.
- **Elixir/Phoenix:** excelente para concurrencia, pero ecosistema financiero más limitado y curva de aprendizaje pronunciada.

### DB
- **MySQL:** menos features (sin arrays, JSONB inferior, sin FOR UPDATE SKIP LOCKED estable hasta 8.0.27).
- **TimescaleDB:** atractivo para histórico time-series, pero agrega complejidad operacional. PostgreSQL puro alcanza para nuestro volumen previsible (años × países × monedas × providers ≈ pocos millones de filas).
- **ClickHouse:** excelente para analytics, pero overkill para serving real-time + billing transaccional.

### Cache
- **Memcached:** menos features (sin pub-sub, sin INCR atómico con expiración, sin tipos complejos).
- **DragonflyDB:** API-compatible con Redis, mejor performance, pero menos maduro y menos managed offerings.

### Scheduler
- **Apache Airflow:** overkill, requiere Python + DAGs + worker infra.
- **cron sistema operativo:** poco flexible, no integra con la app.
- **In-app loop con `tokio::time`:** funciona pero reinventa las features de tokio-cron-scheduler.

## Consecuencias

### Positivas
- Stack consistente Rust de punta a punta — un solo lenguaje para todo el backend.
- Performance suficiente para SLOs sin tuning agresivo.
- Costos infra bajos (Hetzner/Contabo VPS USD 20-40/mes alcanza para Fase 1-3).
- Type-safety end-to-end: queries SQL verificadas, JSON serializado/deserializado tipado, errores explícitos.

### Negativas
- Curva de aprendizaje Rust si se incorporan devs nuevos.
- Compile times largos en cambios grandes.
- Algunos integrations (Stripe) tienen mejor soporte en Node/Python; `stripe-rust` es comunidad-mantenida.

## Notas de implementación

- Versionar Rust con `rust-toolchain.toml` para reproducibilidad.
- CI con `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`.
- Builds offline para CI con `SQLX_OFFLINE=true` y `.sqlx/` commiteado.
