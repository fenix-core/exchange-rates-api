---
paths:
  - "src/routes.rs"
  - "src/v1/**"
  - "src/auth/**"
  - "src/admin/**"
---
# Rutas HTTP

- `/v1` se registra en `src/routes.rs`; `/auth` y `/me`, en `src/auth/handlers.rs`; `/admin`, en `src/admin/mod.rs`.
- Toda ruta de `/admin` se clasifica en `ROUTE_PERMISSIONS` (`src/admin/access.rs`) con un permiso propio de esa acción. Sin eso queda cerrada para el personal.
- `/v1` pasa por la política de acceso (cuotas o límite por IP). No agregar rutas públicas fuera de ella sin decidirlo.
- Handlers con `Result<…, AppError>`; validar la entrada con `AppError::bad_request("tipo-en-kebab", …)`.
- Montos como string, identificadores como `uuid`, y nunca secretos ni hashes en la respuesta.
- Al cambiar algo guardado en cache (key, permisos, límites), invalidarlo en el mismo handler.
- Todo cambio hecho por `/admin` deja, tras guardarse, una línea `info!(target: "audit", …, by = ?principal.users_id(), …)`, sin secretos ni URL de webhooks.
- El contrato lo usan el portal y la app de gestión: en `/v1`, solo cambios compatibles.
- Pasos completos: [`new-endpoint`](../../.ai/playbooks/new-endpoint.md).
