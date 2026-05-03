# ADR 0003 — Validity rules declarativas en JSONB

- **Status:** Aceptado
- **Fecha:** 2026-05-02

## Contexto

Cada fuente de tasas tiene reglas particulares sobre **cuándo es válida** una tasa publicada:

- **Venezuela BCV:** publica jueves 16:00 (vale vie 00:00 → lun 07:59) y viernes 16:00 (vale lun 08:00 → próxima publicación).
- **Argentina BCRA:** vale el mismo día hábil.
- **Costa Rica BCR:** publica hoy, vale mañana.
- **Bolivia BCB:** tasa fija por períodos largos.

Si hardcodeamos estas reglas en código Rust:
- Cada provider nuevo requiere recompilación + deploy.
- Cambios de regla por parte de la fuente requieren parche urgente.
- No se puede testear distintas variantes por configuración sin tocar código.

## Decisión

Las reglas de validez se expresan como un documento JSONB en `providers.validity_rule`. Un **motor declarativo** (`src/providers/validity.rs`) las interpreta a runtime para calcular `valid_from` y `valid_until` de cada tasa.

Esquema soportado: `immediate`, `next_business_day`, `publish_for_window`, `fixed_period`. Detalle completo en [`../specs/13-domain-rules.md`](../specs/13-domain-rules.md).

Ejemplo (Venezuela BCV):

```json
{
  "type": "publish_for_window",
  "timezone": "America/Caracas",
  "holidays_calendar": "VE",
  "holiday_behavior": "shift_forward",
  "publish_windows": [
    {
      "publish_at": {"dow": "THU", "at": "16:00"},
      "valid_from": {"dow": "FRI", "at": "00:00"},
      "valid_until": {"dow": "MON", "at": "07:59:59"}
    },
    {
      "publish_at": {"dow": "FRI", "at": "16:00"},
      "valid_from": {"dow": "MON", "at": "08:00"},
      "valid_until": {"next_publish": true}
    }
  ]
}
```

## Alternativas consideradas

### Hardcoded en cada provider

```rust
fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow {
    let local = published_at.with_timezone(&Caracas);
    match local.weekday() {
        Weekday::Thu => /* ... */,
        Weekday::Fri => /* ... */,
        _ => ValidityWindow::immediate(published_at),
    }
}
```

**Rechazado:** rígido, requiere recompilación por cualquier cambio, duplica código entre providers similares.

### DSL custom

Diseñar un mini-lenguaje propio. **Rechazado:** overkill — JSONB declarativo cubre los 4 patrones identificados; un DSL agrega complejidad sin ganancia.

### Tabla de "ventanas precomputadas"

Generar para cada `published_at` la fila `(provider, published_at, valid_from, valid_until)` por adelantado.

**Rechazado:** acopla la lógica al scheduler, hace difícil corregir errores históricos retroactivos. Calcular on-demand es flexible.

### Cron jobs por provider con validity hardcodeada

**Rechazado:** mezcla concerns (cuándo fetchear vs cuándo vale la tasa).

## Consecuencias

### Positivas
- Agregar provider nuevo con regla compleja = solo INSERT en DB, sin recompilación.
- Corregir reglas en producción vía UPDATE.
- Fácil de testear (load fixtures JSONB y verificar output).
- Reusable across providers similares (varios países LATAM podrían compartir patrón).
- Auditable: el JSONB queda en DB con su `updated_at`.

### Negativas
- El motor del intérprete tiene que mantenerse robusto — bug en el motor afecta a TODOS los providers.
- Validar el JSONB al insertarlo (schema validation en endpoint admin).
- El motor en Rust es más código que el hardcoded — pero amortizado a lo largo de N providers.
- Onboarding requiere entender el schema (mitigado con [`../specs/13-domain-rules.md`](../specs/13-domain-rules.md)).

## Reglas operativas

1. Cualquier provider nuevo debe tener `validity_rule` definida en su migración de seed.
2. Si la regla cambia (la fuente cambia su política), crear migración con `UPDATE providers SET validity_rule = ... WHERE code = ...`.
3. El motor debe ser **defensivo:** si el JSONB está malformado, log error y caer a `ValidityRule::Immediate` (no romper el sistema).
4. Tests del motor cubren cada `type` con casos límite (cambio de timezone, feriados, fines de semana).
5. Endpoint admin para editar `validity_rule` debe validar el schema con `jsonschema` crate o equivalente antes de persistir.
