# Fase 4 — Auth + límites + trials

> Canonical de tareas de esta fase. Convenciones P/C y criterios viven en [`../checklist.md`](../checklist.md).
> Vista por dominio: [`../checklist-vertical.md`](../checklist-vertical.md).

**Specs:** [09-auth](../specs/09-auth.md), [04-rest-api](../specs/04-rest-api.md). Playbook: [new-endpoint](../playbooks/new-endpoint.md).

<!-- resumen-totales:start -->
| Tareas | Hechas | Pendientes | % avance | Estado |
|---|---|---|---|---|
| 17 | 0 | 17 | 0% | 🔲 Por iniciar |
<!-- resumen-totales:end -->

- [ ] [P0/C1] Add deps: jsonwebtoken, argon2, axum-extra (TypedHeader for Authorization)
- [ ] [P0/C2] Migration: users, plans (con solo Free inicial), api_keys, usage_counters
- [ ] [P0/C3] Create `src/auth/jwt.rs` — issue + verify access tokens (15min)
- [ ] [P0/C2] Create `src/auth/refresh.rs` — refresh tokens (30d) + revocation
- [ ] [P0/C2] Password hashing with argon2id (`src/auth/password.rs`)
- [ ] [P0/C3] Create `src/auth/api_key.rs` — gen `xrk_live_<prefix>_<secret>`, SHA-256 hash
- [ ] [P0/C3] Extractor `UserAuth(user_id, role)` via FromRequestParts
- [ ] [P0/C3] Extractor `AuthApiKey(ApiKeyContext)` with Redis cache lookup
- [ ] [P0/C4] Middleware `quota_guard` — INCR Redis daily/monthly buckets → 429 if exceeded
- [ ] [P0/C2] Pre-auth rate limit with `tower_governor` (IP-based, anti-abuse)
- [ ] [P0/C3] Endpoints: `/auth/register`, `/auth/login`, `/auth/refresh`, `/auth/logout`
- [ ] [P0/C3] Endpoints: `/me`, `/me/keys` (GET/POST/DELETE), `/me/usage`
- [ ] [P1/C3] Trial expiry mechanism: configurable days, after N days falls to Free limit
- [ ] [P1/C2] Configurable limits per user/key/IP (admin endpoints to modify)
- [ ] [P2/C3] Admin endpoints: `/admin/users` (list, ban, change role)
- [ ] [P1/C3] Email verification flow (cuando se decida email provider — ver riesgo abajo)
- [ ] [P1/C2] Forgot password flow

> **Bloqueante a decidir antes:** email provider (Postfix self-hosted vs Mailtrap free vs AWS SES pay-as-you-go). Abrir ADR cuando se llegue a esta fase.
