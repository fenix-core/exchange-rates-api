# ADR 0015 — Configuración tipada, validada al arrancar y `APP_MODE`

- **Status:** Aceptado
- **Fecha:** 2026-12-22

## Contexto

La configuración se leía con `env::var(...)` repartido en ~45 lugares de 19 archivos, con 5 copias del parser de booleanos (`"Y" | "YES" | "TRUE"…`). Cada módulo decidía por su cuenta qué hacer con un valor inválido, y casi siempre era **ignorarlo en silencio** (o con un `warn`) y usar el default:

- `SCHEDULER_ENABLED=si` apagaba el scheduler (todo lo no reconocido era `false`).
- `JWT_SECRET` corto apagaba cuentas y API keys con un `warn` que nadie lee.
- `PORT=abc` levantaba en el puerto por defecto, que además difería del documentado (8081 en código, 8181 en README).
- Si Postgres no respondía al arrancar, la API seguía **sin persistencia** aun en producción.
- Algunas variables se leían en cada request o en cada fetch (`VERSION` en `GET /v1`, con un `warn` por request; `SCHEDULER_LOCK_TTL_S`; `IMPORT_SPOOL_DIR`).

Un error de tipeo en el `.env` de producción no fallaba: degradaba el servicio sin aviso.

## Decisión

1. **Un único punto de lectura.** `src/config/` define `Reader` (reglas de parseo comunes y recolección de errores) sobre una fuente abstracta `EnvSource`: `ProcessEnv` en el binario y `MapSource` en tests, así los tests ya no mutan el entorno global del proceso. Cada área mantiene su struct en su módulo (`DatabaseConfig` en `db`, `AuthConfig` en `auth`, etc.), que se construye con `read(&mut Reader)`. `AppConfig` las agrupa y aplica las reglas que cruzan variables.
2. **Validación al arrancar, todos los errores juntos.** Variable sin definir o vacía → default documentado. Definida pero inválida (número, booleano, enum, origen CORS, URL) → **error de arranque**. El proceso sale con la lista completa de variables problemáticas, nunca con el valor del secreto.
3. **Los secretos definidos deben ser válidos.** `JWT_SECRET`, `ADMIN_API_TOKEN` y `WEBHOOK_SIGNING_KEY` más cortos que el mínimo son un error (antes apagaban la función en silencio). Todos los secretos aceptan `*_FILE` (docker secrets). Si `*_FILE` no se puede leer y no hay valor plano de respaldo, es un error.
4. **`APP_MODE`** define qué tan estricto es el arranque con las dependencias:
   - `auto` (default): comportamiento previo. Usa DB y caché externa si están configuradas; si no responden, sigue degradado.
   - `persistent`: **para producción**. La DB es obligatoria, y DB, migraciones y caché externa deben responder al arrancar; si no, el proceso sale y el orquestador lo reintenta, en lugar de servir degradado.
   - `stateless`: ignora la DB aunque esté configurada.
5. **Valores de runtime en `AppState::settings`.** Versión, directorio de spool y TTL del lock se leen una vez al arrancar.
6. **`APP_ROLE`** (`all` | `api` | `worker`) separa las cargas del proceso: `api` sirve HTTP/SSE y escala horizontalmente; `worker` corre el scheduler y el dispatcher de webhooks (uno solo, requiere DB) y su HTTP expone solo `/health/*`. `all` (default) mantiene todo en un proceso. Las réplicas `api` reciben los eventos del worker porque el stream SSE lee el outbox de la DB.
7. **Nuevas variables:** `APP_MODE` y `PROBLEM_TYPE_BASE_URL` (prefijo de los `type` RFC 7807, antes fijo en el código). El default de `PORT` queda alineado con la documentación: **8181**.

## Consecuencias

- Un `.env` con valores inválidos que antes "funcionaba" ahora **no arranca**. Se verificó que el compose y la plantilla `.env` del repo, los `ENV` de ambos Dockerfile y la plantilla del stack de producción cargan sin errores.
- Agregar una variable = una línea en el `read` de su módulo. El parseo, los defaults y el reporte de errores ya están resueltos.
- Los tests de configuración son puros y no tienen carreras (no usan `std::env::set_var`).
- El binario `importer` lee solo `DatabaseConfig`, así no falla por variables de la API que no usa.
- Pendiente (punto e de la revisión de arquitectura): habilitar proveedores por configuración (`PROVIDERS_ENABLED`) sobre este mismo `Reader`.
