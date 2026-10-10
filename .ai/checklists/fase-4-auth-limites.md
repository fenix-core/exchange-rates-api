# Fase 4 — Auth + límites + trials

> Canonical de tareas de esta fase. Convenciones P/C y criterios viven en [`../checklist.md`](../checklist.md).
> Vista por dominio: [`../checklist-vertical.md`](../checklist-vertical.md).

**Specs:** [09-auth](../specs/09-auth.md), [04-rest-api](../specs/04-rest-api.md). Playbook: [new-endpoint](../playbooks/new-endpoint.md).

<!-- resumen-totales:start -->
| Tareas | Hechas | Pendientes | % avance | Estado |
|---|---|---|---|---|
| 17 | 8 | 9 | 47% | 🟡 En progreso |
<!-- resumen-totales:end -->

- [x] [P0/C1] Add deps: jsonwebtoken, argon2, axum-extra (TypedHeader for Authorization) — 2026-10-09: `jsonwebtoken` 9, `argon2` 0.5, `subtle`; el header `Authorization` se parsea a mano (sin `axum-extra`).
- [ ] [P0/C2] Migration: users, plans (con solo Free inicial), api_keys, usage_counters — 2026-10-09: `users`, `refresh_tokens`, `api_keys` hechos (`20261009010000_users_and_api_keys.sql`); `plans` + `usage_counters` van con las cuotas.
- [x] [P0/C3] Create `src/auth/jwt.rs` — issue + verify access tokens (15min) — 2026-10-09: HS256, `sub` = `users.uuid`, `iss` validado, solo HS256.
- [x] [P0/C2] Create `src/auth/refresh.rs` — refresh tokens (30d) + revocation — 2026-10-09: en `repository/refresh_tokens_repo.rs`; rotación de un solo uso por familia + detección de reuso (revoca la familia).
- [x] [P0/C2] Password hashing with argon2id (`src/auth/password.rs`) — 2026-10-09: en `spawn_blocking`; hash dummy para igualar el tiempo con emails inexistentes.
- [x] [P0/C3] Create `src/auth/api_key.rs` — gen `xrk_live_<prefix>_<secret>`, SHA-256 hash — 2026-10-09.
- [x] [P0/C3] Extractor `UserAuth(user_id, role)` via FromRequestParts — 2026-10-09: relee el usuario en cada request (un ban aplica al instante).
- [x] [P0/C3] Extractor `AuthApiKey(ApiKeyContext)` with Redis cache lookup — 2026-10-09: cache `auth:key:{prefix}` 60 s (Redis o in-memory), comparación en tiempo constante; aún no aplicado a `/v1/*` (va con `quota_guard`).
- [ ] [P0/C4] Middleware `quota_guard` — INCR Redis daily/monthly buckets → 429 if exceeded
- [ ] [P0/C2] Pre-auth rate limit with `tower_governor` (IP-based, anti-abuse)
- [x] [P0/C3] Endpoints: `/auth/register`, `/auth/login`, `/auth/refresh`, `/auth/logout` — 2026-10-09.
- [ ] [P0/C3] Endpoints: `/me`, `/me/keys` (GET/POST/DELETE), `/me/usage` — 2026-10-09: `/me` y `/me/keys` hechos; `/me/usage` va con las cuotas.
- [ ] [P1/C3] Trial expiry mechanism: configurable days, after N days falls to Free limit
- [ ] [P1/C2] Configurable limits per user/key/IP (admin endpoints to modify)
- [ ] [P2/C3] Admin endpoints: `/admin/users` (list, ban, change role)
- [ ] [P1/C3] Email verification flow (cuando se decida email provider — ver riesgo abajo)
- [ ] [P1/C2] Forgot password flow

> **Bloqueante a decidir antes:** email provider (Postfix self-hosted vs Mailtrap free vs AWS SES pay-as-you-go). Abrir ADR cuando se llegue a esta fase.
