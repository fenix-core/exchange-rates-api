# ADR 0002 — Precisión decimal: `rust_decimal` + `NUMERIC(28, 12)`

- **Status:** Aceptado
- **Fecha:** 2026-05-02
- **Supersede:** N/A

## Contexto

Las tasas de cambio son datos financieros. Los errores de punto flotante (`f32`, `f64`) son inaceptables porque:

1. `0.1 + 0.2 != 0.3` en IEEE 754.
2. Multiplicación/división acumulan errores que se amplifican cuando el cliente convierte montos grandes (USD 1,000,000 a VES con tasa 36.4250 — un error de 0.0001% son cientos de bolívares).
3. Comparaciones de tasas (subió/bajó) pueden dar falsos positivos por epsilon.
4. Algunas monedas (cripto) requieren más decimales que otras (BTC: 8, USDT: 6, fiat: 2-4).

## Decisión

### En código Rust: `rust_decimal::Decimal`

```toml
rust_decimal = { version = "1", features = ["serde-with-str"] }
rust_decimal_macros = "1"
```

- **Nunca** usar `f32`/`f64` para montos, tasas, fees, ni resultados de conversión.
- `Decimal` soporta hasta 28 dígitos significativos con escala variable.
- `serde-with-str` serializa a string en JSON (evita pérdida en parsers JS que usan `Number`).

### En PostgreSQL: `NUMERIC(28, 12)`

- 28 dígitos totales, 12 decimales — cubre desde fracciones de Satoshi hasta tasas de monedas hiperdevaluadas (ej. millones de unidades por dólar).
- Mapeado automático a `Decimal` por el feature `rust_decimal` de sqlx.

### En API JSON: rate como string

```json
{ "rate": "36.4250", "inverted_rate": "0.027453669" }
```

**No** como número:
```json
{ "rate": 36.4250 }   // ✗ JS parsea como float
```

Esto evita pérdida de precisión en clientes JavaScript/TypeScript donde `Number` es double IEEE 754.

## Alternativas consideradas

### `f64` con factor de escala (cents/satoshis)

Convertir todo a entero (ej. tasa 36.4250 → guardada como 364250 con escala 4). Funciona pero:
- Cada operación requiere recordar la escala.
- Conversiones entre monedas con escalas distintas son frágiles.
- No escala bien a cripto (BTC con 8 decimales).

### `bigdecimal` crate

Funciona, pero `rust_decimal` tiene mejor performance para nuestro caso (28 dígitos cubre todo) y mejor integración con sqlx.

### `f64` + tolerancia epsilon

Inaceptable para money. Discusión cerrada.

## Consecuencias

### Positivas
- Cero errores de redondeo en cálculos.
- Comparaciones exactas (sube/baja/igual) determinísticas.
- Compatibilidad cripto/fiat sin cambios de schema.
- Cliente JS/Python puede parsear el string con sus propias librerías de Decimal sin pérdida.

### Negativas
- Performance ~10x más lenta que `f64` (irrelevante a nuestra escala).
- Clientes que usen `Number` directamente perderán precisión — pero el contrato es "tratar como string".
- Migración de cualquier código existente con `f64` a `Decimal` requiere refactor. Cuando se haga la Fase 1, todo el modelo `RateResponse` debe migrarse.

## Reglas operativas

1. **Nunca** convertir `Decimal → f64` salvo para presentación visual final (ej. gráfico). Si lo hacés, justificar en comentario.
2. División: usar `checked_div` y manejar `None` explícitamente (cero divisor).
3. Comparaciones: `Ord` está implementado correctamente, usar `<`/`>`/`==`.
4. Format en logs: usar `{}` (default Display, mantiene precisión) no `{:.4}` salvo intención explícita.
5. Tests: comparar con `assert_eq!(decimal!(36.4250), other)` usando `rust_decimal_macros::dec!` o `Decimal::from_str`.
