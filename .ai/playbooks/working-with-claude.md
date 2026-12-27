---
name: working-with-claude
description: >
  Meta-playbook for working effectively with Claude (or any AI coding assistant) on
  this project across multiple sessions. Covers session bootstrap, hand-off between
  sessions, commit cadence, common pitfalls, and tooling tips. Read this whenever a
  new session starts, especially if it's a session resumed after a long break.
tools: Read, Write, Edit, Bash, Grep, Glob
---

# Cómo trabajar con Claude en este proyecto

> Meta-playbook para hacer sesiones de IA productivas y mantener consistencia entre sesiones. Complementario al [`session-bootstrap.md`](../prompts/session-bootstrap.md) raíz, que es el prompt copy-paste de arranque.

## Filosofía

Este proyecto está diseñado para que **cualquier sesión de IA pueda retomar el contexto en ~5 minutos** leyendo 3-4 archivos. Eso solo funciona si:

1. La documentación en `.ai/` se mantiene viva (no decae).
2. Las decisiones quedan en ADRs, no en memoria del chat.
3. Cada sesión cierra dejando el estado documentado.
4. Las reglas operativas (idioma, naming, política OSS, etc.) son explícitas y respetadas.

## Cómo abrir una sesión nueva

### Paso 1: Pre-arranque (terminal, opcional)

```bash
npx claude-mem start
```

Solo si tenés Bun instalado. Le da memoria persistente entre sesiones (búsqueda de observaciones pasadas).

### Paso 2: Pegar el prompt de [`session-bootstrap.md`](../prompts/session-bootstrap.md)

Reemplazando la sección "Lo que voy a hacer en esta sesión" con tu tarea concreta. El prompt fuerza a Claude a:

1. Leer brief, índice y current-state antes de tocar nada.
2. Aplicar las reglas globales (ADRs congelados, idioma, OSS-only).
3. Cerrar la sesión actualizando current-state.md.

### Paso 3: Confirmar que leyó

Antes de pedirle código, validá que entendió:

> "Resumime en 3 bullets qué encontraste en current-state.md y qué fase del roadmap aplica a esta sesión."

Si la respuesta es vaga o inventa, **algo no leyó bien** — pedile que vuelva a leer.

## Cómo cerrar una sesión

### Antes de quedarte sin batería / time-box

1. **Update current-state.md:** `Actualizá .ai/context/current-state.md con: completado, pendiente, último commit hash.`
2. **Sugerí commits agrupados:** `Sugerime 2-3 commits separados con mensajes en inglés conventional commits.`
3. **TODOs en código:** si quedaron cosas a medio hacer, comentario `// TODO(session-YYYY-MM-DD): ...` para que el próximo Claude los encuentre con grep.
4. **Decisiones nuevas → ADRs:** si la sesión llegó a alguna decisión arquitectónica firme, abrí ADR antes de cerrar.

### Después de mergear PRs grandes

Updateá:
- `.ai/context/current-state.md` (estado del código).
- El checklist de la fase en el hub (`../exchange-rates-stack/.ai/checklists/`), en un PR de ese repo.
- `.ai/skills.md` si instalaste/removiste skills.

## Reglas que protegen contra "regresiones de IA"

Estas las podés repetir al inicio de sesiones grandes, o referenciarlas cuando Claude se desvíe:

### 1. ADRs son contrato, no propuesta

> "Las decisiones de `.ai/decisions/` están congeladas. Si tenés una objeción, escribí un ADR nuevo que las supersede. NO las re-discutas en mitad de una tarea."

### 2. Verificar antes de inventar

> "Antes de proponer un crate/lib/SaaS:
> - Verificá contra ADR 0007 (no paid SaaS).
> - Buscá en `Cargo.toml` si ya está.
> - Si es novel, abrí discusión antes de agregar."

### 3. Idioma estricto en código

> "Código + comentarios + logs + mensajes de error técnicos en inglés. Docs en `.ai/` en español. Excepción: nombres propios (BCV, BCRA, VES). Ver ADR 0009."

### 4. Specs son contrato

> "Si una spec dice X, aplicá X sin negociar. Si tenés objeción, levantala antes de codear, no en mitad del trabajo."

### 5. No expandir scope

> "La tarea es Y. No hagas refactor 'mientras estoy acá'. Si ves algo que necesita refactor, listalo al final de la sesión como TODO o ADR sugerido."

## Workflow de commits

### Frecuencia

| Cuándo | Por qué |
|---|---|
| Al cerrar una tarea cohesiva del roadmap | Atomic, fácil de revertir |
| Antes de un break largo / batería baja | No perder trabajo |
| Cuando un ADR se "congela" | El ADR como commit independiente es buscable |
| Después de migración grande (Axum, sqlx, etc.) | Separar refactor de feature |

### Mensajes

Conventional commits en inglés (ADR 0009):

```
feat: <descripción> — para features nuevas
fix: <descripción> — para bugs
docs: <descripción> — para .ai/, README, comentarios
refactor: <descripción> — sin cambio funcional
chore: <descripción> — deps, config, build
test: <descripción> — solo tests
perf: <descripción> — performance
```

Pidele a Claude: `Armá los commits agrupados por área e intención. Mensajes en inglés conventional commits.`

### Co-author

No agregar co-author de Claude por defecto, salvo que lo pidas explícitamente. Los commits deben verse como tuyos.

## Tooling útil

### Plan Mode (Shift+Tab en Claude Code)

Cuándo: tareas no triviales (>3 archivos, refactor, fase nueva del roadmap).
Beneficio: revisás el plan antes de que Claude toque código. Evita sorpresas.
Costo: ~2 min extra por sesión, pero ahorra horas de undo.

### Fast Mode (`/fast` en Claude Code)

Cuándo: ediciones mecánicas (renames, traducciones, formato).
Cuándo NO: decisiones arquitectónicas, debugging complejo.
Solo Opus 4.6.

### Background Bash (`run_in_background: true`)

Cuándo: procesos largos (`cargo build` grande, downloads, generación de schemas).
Beneficio: Claude sigue trabajando en otras cosas mientras corre.

### Skills (`npx skills list`)

14 skills instalados al 2026-05-03. Claude los invoca automáticamente cuando matchea contexto. Si Claude no los está usando para algo obvio (ej. PostgreSQL para diseño de schema), pedile explícitamente: `Invocá el skill postgresql-expert para esto.`

### `claude-mem`

Memoria persistente entre sesiones. Útil para:
- "¿Qué decidimos sobre X la semana pasada?" — `npx claude-mem search "X"`
- Onboarding rápido de un Claude nuevo a una sesión larga.

**No reemplaza** ADRs/specs. Es memoria de conversación, no de decisiones formales.

### Subagents (Task tool)

Cuándo Claude debería spawnar agents:
- Búsqueda amplia ("Explorar la estructura del proyecto") — usa Explore agent.
- Plan de implementación complejo — usa Plan agent.
- Tareas independientes en paralelo — varios general-purpose agents en una sola call.

Si Claude está haciendo búsquedas seriales largas, sugerile: `Spawneá un Explore agent para esto en paralelo.`

## Common pitfalls

### Claude default a español en código

**Síntoma:** ves comentarios o variables en español.
**Fix:** repetir ADR 0009 en el prompt. Si persiste, pegale el ADR completo en el prompt inicial.

### Claude propone Sentry/Auth0/Datadog/Clerk

**Síntoma:** sugiere SaaS paid.
**Fix:** "ADR 0007 excluye [tool]. Proponé alternativa OSS o vamos sin esa funcionalidad."

### Claude ignora la regla de tablas (PK `{tabla}_id`)

**Síntoma:** propone migración con `id` simple.
**Fix:** linkear ADR 0006 + playbook new-migration. Este es muy frecuente — vale la pena recordárselo en el prompt si la sesión va a tocar DB.

### Claude usa `f64` para money

**Síntoma:** structs con `pub rate: f64`.
**Fix:** ADR 0002. Si el código actual usa `f64` (legacy), pedirle migrarlo a `Decimal` antes de extender.

### Claude expande scope sin pedir permiso

**Síntoma:** "Aprovecho que estoy acá y refactoreo Y también".
**Fix:** "La tarea es Y. Si ves algo que necesita refactor, listalo al final como TODO."

### Claude inventa funciones/archivos que no existen

**Síntoma:** referencias a `xyz_repo::method()` que nunca creó.
**Fix:** "Verificá con grep antes de asumir que existe. Si no existe, decímelo, no lo inventes."

### Claude responde sin leer la spec

**Síntoma:** respuestas vagas o contradictorias con la spec.
**Fix:** validar comprensión antes de codear: "Resumime los puntos clave de specs/06-providers.md."

## Cuándo abrir un ADR nuevo

✅ Decisiones arquitectónicas que afectan múltiples specs.
✅ Cambios en política operacional (idioma, OSS, infraestructura).
✅ Trade-offs significativos donde la elección no es obvia.

❌ Detalles de implementación.
❌ Cambios de naming.
❌ Bugfixes.
❌ Features que ya están en el roadmap.

Si dudás, abrí el ADR. Cuestan poco escribir y ahorran re-discusiones eternas.

## Cuándo abrir/actualizar un spec

✅ Nueva área técnica del sistema (ej. payments, search).
✅ Cambio mayor en cómo se implementa algo (DB convention, framework).
✅ Documentar patrones reusables.

❌ Documentar código específico (eso es comentarios + tests).
❌ Tutorial de "cómo correr el proyecto" (eso es README).

## Cómo lidiar con sesiones interrumpidas

### Si te corta la batería / disconnect

1. **Lo último guardado en disco está OK.** Cada Edit/Write es un save inmediato.
2. **Claude-mem persiste observaciones.** Cuando vuelvas, puede recordar contexto reciente.
3. **Tu próxima sesión** abrila con el prompt + leer current-state.md. El próximo Claude debería poder retomar.

### Si la sesión se vuelve confusa / Claude se pierde

1. `/clear` para resetear el contexto.
2. Re-pegá el prompt.
3. Acotá la tarea: "Hagamos solo X. Ignoremos Y por ahora."

### Si Claude se traba en un loop

1. Cancelá la respuesta.
2. Reformulá la pregunta más específica.
3. Si persiste, `/clear` y empezá de nuevo con tarea más chica.

## Plantillas de mensajes útiles

### "Validar antes de codear"

```
Antes de tocar código:
1. Leé los archivos relevantes (listame cuáles).
2. Decime qué cambios harías.
3. Esperá mi confirmación antes de editar.
```

### "Confirmá la causa raíz"

```
No quiero el fix todavía. Quiero la causa raíz confirmada.
1. Hipótesis.
2. Evidencia (test mínimo, logs, EXPLAIN, etc.).
3. Confirmación.
Después decidimos el fix.
```

### "Explicame por qué"

```
Antes de aplicar [decisión], explícame:
1. Por qué esta opción.
2. Qué alternativas evaluaste.
3. Qué trade-off aceptamos.
```

### "Cerrá la sesión"

```
Antes de terminar:
1. Actualizá .ai/context/current-state.md.
2. Sugerí 2-3 commits separados con mensajes conventional commits en inglés.
3. Listame TODOs que quedaron pendientes.
```

## Métricas de salud de una sesión

Si tu sesión tiene estos signos, **probablemente estás en mal camino**:

- Claude editando sin haber leído `.ai/context/current-state.md`.
- Decisiones arquitectónicas siendo "decididas" en chat sin ADR.
- Cambios mezclados de varias tareas en un mismo momento.
- Re-discusión de algo que ya está en un ADR.
- Más de 3 archivos `.ai/` editados en una sesión "de código" (señal de scope creep en docs).
- Comentarios apareciendo en español en código nuevo.

Cortá, resetea, replantá la tarea más acotada.

## Anti-patrones a evitar

| Anti-patrón | Por qué malo | Mejor |
|---|---|---|
| "Hacé lo que creas mejor" | Claude inventa | Especificá la decisión o pasale el ADR |
| Sesiones de 8 horas sin commits | Pérdida en cualquier cuelgue | Commit por tarea cohesiva |
| Editar `.ai/decisions/` para "actualizar" un ADR | ADRs son inmutables | Crear ADR nuevo que supersede |
| Pegar 50 archivos en el prompt inicial | Claude se pierde | 3-4 archivos curados + leelos antes |
| No actualizar current-state.md | Próxima sesión empieza ciega | Update obligatorio al cierre |
| Claude proponiendo nuevos planes sin ADR | Scope creep | Si es decisión, ADR; si es TODO, listarlo |

## Referencias

- Prompt template: [`session-bootstrap.md`](../prompts/session-bootstrap.md) en root.
- Brief inicial IA: [`.ai/CLAUDE.md`](../CLAUDE.md).
- Índice por situación: [`.ai/context/MEMORY.md`](../context/MEMORY.md).
- Estado actual del código: [`.ai/context/current-state.md`](../context/current-state.md).
- Roadmap: [`.ai/ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md).
- Decisiones congeladas: [`.ai/decisions/`](../decisions/).
- Specs técnicas: [`.ai/specs/`](../specs/).
- Otros playbooks: [`.ai/playbooks/`](../playbooks/).
- Skills disponibles: [`.ai/skills.md`](../skills.md).
