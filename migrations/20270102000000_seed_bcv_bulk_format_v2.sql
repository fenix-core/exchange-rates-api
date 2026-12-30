-- Seed: native bulk format v2 for BCV. Same layout as v1 plus the 2021
-- redenomination.
--
-- On 2021-10-01 Venezuela dropped six zeros and the ISO code stayed `VES`
-- (`VED` names the new unit but did not replace it). Workbooks quote value
-- dates before that day in the old unit (USD 4,138,617.5603 on 2021-09-29,
-- 4.18178183 on 2021-10-04), so v1 would store a series that falls a million
-- times. v2 divides them by 1,000,000 and keeps the figure in `rates.raw`.
--
-- v1 is deprecated, not edited (spec 08 "Versionado").

SET search_path TO app, public;

UPDATE bulk_format_versions v
SET deprecated_date = DATE '2026-12-30'
FROM providers p
WHERE p.providers_id = v.providers_id
  AND p.code = 've_bcv'
  AND v.version_label = 'v1'
  AND v.deprecated_date IS NULL;

INSERT INTO bulk_format_versions (providers_id, version_label, introduced_date, spec)
SELECT
    p.providers_id,
    'v2',
    DATE '2020-01-01',
    '{
        "format_label": "BCV — Tipo de Cambio de Referencia SMC (XLS trimestral, una hoja por día)",
        "format_url": "https://www.bcv.org.ve/estadisticas/tipo-cambio-de-referencia-smc",
        "notes": "published_at = Fecha Valor (D5) a las 00:00 America/Caracas. Tasa = Venta (ASK) Bs./M.E., en la unidad vigente desde 2021-10-01.",
        "container": "spreadsheet",
        "sheets": "all",
        "header_row": 9,
        "skip_rows": 1,
        "timezone": "America/Caracas",
        "published_at_cell": {"cell": "D5", "format": "Fecha Valor: %d/%m/%Y"},
        "stop_when": {"position": 2, "prefix": "NOTA"},
        "redenominations": [{"before": "2021-10-01", "divide_by": "1000000"}],
        "columns": [
            {"position": 2, "source_name": "",             "type": "currency_code", "maps_to": "currency", "required": true, "on_unknown": "skip"},
            {"position": 3, "source_name": "Moneda/País",  "type": "string"},
            {"position": 4, "source_name": "Compra (BID)", "type": "ignored", "notes": "M.E./US$"},
            {"position": 5, "source_name": "Venta (ASK)",  "type": "ignored", "notes": "M.E./US$"},
            {"position": 6, "source_name": "Compra (BID)", "type": "ignored", "notes": "Bs./M.E."},
            {"position": 7, "source_name": "Venta (ASK)",  "type": "decimal", "maps_to": "rate", "required": true, "notes": "Bs./M.E. — tasa oficial publicada"}
        ]
    }'::jsonb
FROM providers p
WHERE p.code = 've_bcv'
ON CONFLICT (providers_id, version_label) DO NOTHING;
