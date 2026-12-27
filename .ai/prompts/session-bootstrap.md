# Plantillas para abrir una sesión

El brief ([`AGENTS.md`](../../AGENTS.md)) se carga solo en Claude Code y en las herramientas que leen `AGENTS.md`: basta con pedir la tarea. Si la herramienta no lo lee, empezar con: `Lee AGENTS.md y sigue su tabla de qué leer según la tarea.`

---

## Variantes rápidas según tipo de sesión

Copiar la que aplique y completar lo que está entre corchetes.

### Continuar fase del roadmap

```
Continuar [Fase X, tarea Y] del checklist del hub (../exchange-rates-stack/.ai/checklists/).
Verificá en el código qué parte ya existe.
Entrá en plan mode antes de tocar código.
```

### Agregar provider nuevo

```
Agregar el proveedor [nombre] de [país]. Fuente: [URL]. Usá el skill new-provider.
```

### Code review

```
Code review del último PR (o del branch actual).
Invocá rust-best-practices + postgresql-expert + api-security-best-practices.
Verificá: ADR 0009 (idioma código), 0006 (convención tablas), 0002 (decimal).
Foco: money handling, auth/scopes, SQL injection, secret leaks.
```

### Research / no codear

```
Esta sesión es solo investigación — no escribas código, no edites archivos del repo
salvo .ai/. Quiero que me ayudes a entender X / decidir Y. Si llegamos a una decisión
firme, sugerí un ADR pero no lo escribas hasta que confirme.
```

### Ejecutiva / "hacé lo del plan"

```
Confío en el plan de ../exchange-rates-stack/.ai/ROADMAP.md Fase X Tarea Y. Ejecutá end-to-end siguiendo el
playbook correspondiente. Pausá solo si hay decisión arquitectónica que necesite ADR
nuevo, o si encontrás un bug en el plan.
```

### Reordenar docs

```
No tocar src/. Solo .ai/ y archivos de configuración (Cargo.toml, docker-compose,
READMEs). Cambios reversibles únicamente. Después de cada edit grande, decime qué
hiciste antes de seguir con la siguiente.
```

### Debugging producción

```
Hay un bug en [descripción precisa]. Antes de proponer fix:
1. Leé el código relevante.
2. Formulá hipótesis.
3. Confirmá la causa raíz con un test mínimo o EXPLAIN si es DB.
No tocar código hasta confirmar la causa raíz.
```

### Migración / refactor grande

```
Refactor: [descripción]. Tomalo como Tarea 0 antes de cualquier feature work.
Plan mode obligatorio. ADR si la decisión es no-trivial.
Confirmar paridad funcional con tests existentes antes de mergear.
```

---

## Notas finales

- Este archivo NO es un ADR ni una spec — es un template operativo para humanos que abren sesiones de IA.
- Si querés actualizarlo, hacelo libremente. No hace falta ADR para cambiar este prompt.
- El playbook completo de cómo trabajar con Claude está en [`.ai/playbooks/working-with-claude.md`](../playbooks/working-with-claude.md).
