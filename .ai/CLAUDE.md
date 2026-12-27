# `.ai/` — Mapa de la carpeta

Las reglas y la tabla de qué leer según la tarea están en [`AGENTS.md`](../AGENTS.md).

| Carpeta | Contiene | Cuándo abrirla |
|---|---|---|
| `context/current-state.md` | Lo que existe hoy en el código | Antes de asumir que algo existe |
| `context/MEMORY.md` | Índice por situación | Si la tabla de `AGENTS.md` no alcanza |
| `decisions/` | ADR de la API, con índice en `README.md` | Antes de proponer un diseño |
| `specs/` | Diseño por área, construido y planeado | Solo la del área; índice en `00-overview.md` |
| `playbooks/` | Pasos para tareas recurrentes | Al agregar proveedor, endpoint o migración |
| `prompts/` | Plantillas para quien abre una sesión | Solo si se piden |
| `skills.md` | Skills instalados | Al instalar o quitar uno |

El plan, el negocio, el glosario y los ADR comunes están en el hub: `../exchange-rates-stack/.ai/`.

Al terminar un cambio visible: actualizar `context/current-state.md` aquí y marcar la tarea en el checklist del hub.

En `.claude/skills/`, los enlaces simbólicos son externos y se gestionan con `npx skills`. Las carpetas reales son nuestras y se editan a mano.
