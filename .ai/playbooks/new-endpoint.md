---
name: new-endpoint
description: >
  Use this agent when adding a new REST endpoint to the API (handlers under /v1/*, /me/*,
  /admin/*, /auth/*). Enforces routing conventions, RFC 7807 problem+json errors, permissions and tests.
  Triggers on requests like "add endpoint X", "create POST /me/foo", "new route", or
  "agregar endpoint/ruta/handler".
tools: Read, Write, Edit, Bash, Grep, Glob
---

# Agregar un endpoint REST

Convenciones en [`.claude/rules/http-layer.md`](../../.claude/rules/http-layer.md); contrato en la [spec 04](../specs/04-rest-api.md).

## Antes de escribir

Definir método y ruta, quién puede llamarlo, entrada, salida, errores propios y si cambia datos.

| Prefijo | Quién entra | Dónde va |
|---|---|---|
| `/v1/…` | Público, con cuota de API key o límite por IP | Handler en `src/v1/`, ruta en `src/routes.rs` |
| `/auth/…`, `/me/…` | Cuenta de usuario (extractor `UserAuth`) | `src/auth/handlers.rs`; los webhooks, en `src/auth/webhooks.rs` |
| `/admin/…` | Personal con permiso, o el token break-glass | Handler en `src/admin/`, ruta en `src/admin/mod.rs` |

## Pasos

1. **SQL** en `src/repository/`, con su test. Si cambia el esquema, primero [`new-migration`](new-migration.md).
2. **Handler.** Ejemplo real, de `src/admin/limits.rs`:

   ```rust
   pub async fn put_plan(
       State(state): State<AppState>,
       Path(code): Path<String>,
       Json(body): Json<PlanLimits>,
   ) -> Result<Json<JsonValue>, AppError> {
       ensure_non_negative(&[body.daily_quota, body.monthly_quota, Some(body.trial_days)])?;
       let plan = plans_repo::set_limits(pool(&state)?, &code, body.daily_quota, body.monthly_quota, body.trial_days)
           .await?
           .ok_or_else(|| AppError::NotFound(format!("plan `{code}` not found")))?;
       Ok(Json(json!({ "data": plan })))
   }
   ```

3. **Ruta** en el router que indica la tabla.
4. **Permiso** (solo `/admin`): clasificar la ruta en `ROUTE_PERMISSIONS` (`src/admin/access.rs`), con un permiso por acción: no reutilizar el de otra. Un permiso nuevo necesita además una migración que lo cree y lo asigne a sus roles, siempre también a `super_admin`: no lo recibe solo, y un test lo comprueba.
5. **Tests.** Si usa la base, con `#[sqlx::test]`, y las funciones de `src/test_support.rs`:

   ```rust
   #[sqlx::test(migrations = "./migrations")]
   #[ignore = "requires Postgres (DATABASE_URL)"]
   async fn unknown_plan_is_404(pool: PgPool) {
       let state = state_with(pool, vec![]);
       // build the request, then: let (status, headers, body) = send(state, request).await;
   }
   ```

   Cubrir el caso feliz, la entrada inválida, sin credenciales (401) y sin permiso (403).
6. **Docs:** la spec 04, la tabla de endpoints de [`current-state.md`](../context/current-state.md), el README si es público, y la tarea en el [checklist del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md).

## Antes de abrir el PR

- [ ] Errores con `AppError`; ningún detalle interno llega al cliente.
- [ ] Montos como string e identificadores como `uuid`.
- [ ] Códigos correctos: 201 al crear, 204 al borrar, 200 al leer.
- [ ] Respuestas con credenciales llevan `Cache-Control: no-store`.
- [ ] Se invalida la cache de lo que cambió.
- [ ] En `/v1`, el cambio es compatible con los clientes actuales.

OpenAPI (`utoipa`) y los filtros RSQL están decididos pero no existen todavía: no anotar handlers con ellos.
