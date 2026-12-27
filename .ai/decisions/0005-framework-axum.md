# ADR 0005 — Framework HTTP: migrar Actix-web → Axum

- **Status:** Aceptado
- **Fecha:** 2026-05-02
- **Supersede parcialmente:** [ADR 0001](0001-stack.md) (sección "Web framework")

## Contexto

[ADR 0001](0001-stack.md) eligió `actix-web 4` porque ya estaba en el repo. Antes de empezar Fase 1 (refactor a provider trait + sqlx + Redis + scheduler), reevaluamos la decisión porque toda la capa HTTP se va a reescribir de todas formas.

Trade-off principal entre Actix y Axum a 2026:

| Dimensión | Actix-web 4 | Axum 0.8 |
|---|---|---|
| Performance bruto | Top tier (TechEmpower) | ~10-15% menor (irrelevante a 5k req/s) |
| Madurez | Muy madura, 7+ años | Madura, 4 años, backed by tokio team |
| Modelo de concurrencia | Actor model (heredado) + async | Solo async/tokio puro |
| Middleware | Sistema propio | Tower (ecosistema Rust unificado) |
| Extractors | Sí, propios | Sí, más simples y composables |
| Integración utoipa | `utoipa-actix-web` (funcional) | `utoipa-axum` (más limpio, mejor mantenido) |
| Integración sqlx/redis | Buena | Equivalente |
| Momentum 2024-2026 | Estancado/declinante | Creciente (Cloudflare, Discord, nuevos crates) |
| Boilerplate handlers | Mayor | Menor |

## Decisión

Migrar a **Axum 0.8** como **Tarea 0 de Fase 1**, antes de cualquier refactor de providers/sqlx/cache.

Stack HTTP final:

```toml
axum = { version = "0.8", features = ["macros", "multipart"] }
tower = { version = "0.5", features = ["util", "limit", "timeout"] }
tower-http = { version = "0.6", features = [
  "trace", "cors", "request-id", "compression-full", "limit", "timeout"
] }
hyper = "1"
tokio = { version = "1", features = ["full"] }
```

Para OpenAPI/Swagger:

```toml
utoipa = { version = "5", features = ["axum_extras", "chrono", "decimal", "uuid"] }
utoipa-axum = "0.2"
utoipa-swagger-ui = { version = "8", features = ["axum"] }
```

## Razones

1. **Costo marginal mínimo:** Fase 1 ya va a tocar todos los handlers (provider trait, lectura DB/cache, decimal types). Swap de framework agrega ~15% al esfuerzo del refactor que ya está planeado. Postergar a Fase 3-4 multiplicaría por 5 el costo cuando ya haya auth, scheduler, billing, webhooks.

2. **Ecosistema Tower:** middleware y layers son reusables across crates (`tower-http`, `tower-governor`, `tower_sessions`, etc.). Actix tiene su propio sistema más cerrado. Tower es el estándar de facto para Rust async.

3. **Ergonomía de extractors:** Axum hace handlers más limpios:
   ```rust
   async fn get_rate(
       State(state): State<AppState>,
       Path((country, provider, currency)): Path<(String, String, String)>,
       AuthApiKey(ctx): AuthApiKey,
   ) -> Result<Json<RateResponse>, AppError> { ... }
   ```
   vs Actix:
   ```rust
   async fn get_rate(
       data: web::Data<AppState>,
       path: web::Path<(String, String, String)>,
       auth: AuthApiKeyExtractor,
   ) -> Result<HttpResponse, AppError> { ... }
   ```

4. **utoipa más limpio en Axum:** `utoipa-axum` resuelve rutas automáticamente desde el `Router`, sin necesidad de duplicar paths en `#[utoipa::path]`. `utoipa-actix-web` requiere repetir.

5. **Momentum:** la comunidad Rust async migra a Axum. En 12-18 meses Actix será claramente segunda opción. Apuntar al stack ganador minimiza riesgo de obsolescencia.

6. **Skill instalado:** ya hay `axum-web-framework` skill instalado (`manutej/luxor-claude-marketplace`), lo cual valida el switch.

## Alternativas consideradas

### Quedarse en Actix-web

**Rechazado:** ahorra 15% de esfuerzo en Fase 1 pero cobra dividendos negativos en cada fase posterior. Tower middleware no se puede usar sin un wrapper custom; utoipa requiere más boilerplate; comunidad disminuye.

### Migrar a Poem o Rocket

**Rechazado:** Poem tiene menos tracción que Axum; Rocket aún tiene problemas de async/sync mixing y comunidad más chica. Axum es la elección segura.

### Migrar más adelante (Fase 3+)

**Rechazado:** ver razón #1. El costo crece exponencial con el código que se acumula.

### Mantener Actix y portar solo nuevas features a Axum (split)

**Rechazado:** mantener dos stacks HTTP en paralelo es operacionalmente caro y confunde a contributors. All-in en uno solo.

## Consecuencias

### Positivas
- Stack alineado con la dirección del ecosistema Rust async.
- Menos boilerplate en handlers nuevos (Fase 2 en adelante agrega ~30 endpoints).
- Tower middleware reusable para rate limiting, auth, observabilidad.
- Mejor integración utoipa → menos friction para mantener docs OpenAPI.
- Reuse de tower-http para CORS, compression, tracing, request-id.

### Negativas
- ~10-15% throughput menor en benchmarks sintéticos (irrelevante: SLO p95 < 50ms a 5k rps lo cubre Axum sobradamente).
- Refactor obligatorio de los 8 handlers actuales en Fase 1 Tarea 0.
- Si entra un dev con expertise en Actix, curva de aprendizaje (mitigada por skill `axum-web-framework`).

## ¿Cambia el ORM?

**No.** Axum y Actix son frameworks HTTP — el ORM (sqlx) es independiente. Toda la spec [`02-database.md`](../specs/02-database.md) y [`03-orm.md`](../specs/03-orm.md) sigue válida sin cambios. Lo único que cambia es **cómo el handler obtiene el `PgPool`** del state (en Axum: `State(state): State<AppState>` extractor).

## Reglas operativas

1. Toda spec que mencione Actix-web debe actualizarse: [`01-framework.md`](../specs/01-framework.md) (rewrite completo), [`04-rest-api.md`](../specs/04-rest-api.md) (utoipa), [`08-importer.md`](../specs/08-importer.md) (multipart), [`09-auth.md`](../specs/09-auth.md) (middleware → tower layers), [`12-observability.md`](../specs/12-observability.md) (tracing-actix-web → tower-http TraceLayer).
2. Tarea 0 de Fase 1 en [`ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md): migrar el binario actual a Axum **antes** de tocar providers o DB.
3. Verificación: tests existentes (cuando se escriban) deben pasar; benchmark `wrk -t4 -c100 /v1/ve/bcv/usd` debe estar en el orden de magnitud actual.
