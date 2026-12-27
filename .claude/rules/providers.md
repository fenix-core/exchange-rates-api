---
paths:
  - "src/providers/**"
---
# Proveedores de tasas

- Registrar en `src/providers/catalog.rs`: una entrada en `KNOWN_PROVIDERS` y un caso en `build`.
- Parsear en una función pura, probada con una respuesta real capturada. La CI nunca llama a la fuente: esos tests van tras `LIVE_PROVIDER_TESTS=1`.
- Números JSON con `http::decimal_from_raw`, nunca `f64`. Respuesta HTTP con `http::check_status`.
- Sin cambios respecto a la última lectura: `Err(ProviderError::NoChange)`, no una lista vacía.
- `published_at` en UTC, convertido desde la hora local de la fuente.
- El horario y la vigencia vienen de la tabla `providers`, no del código.
- Una credencial se declara en la configuración de proveedores; sin ella, el proveedor no se registra.
- Pasos completos: [`new-provider`](../../.ai/playbooks/new-provider.md).
