-- Seed: native bulk format v1 for BCV — "Tipo de Cambio de Referencia SMC".
--
-- Official download: bcv.org.ve → Estadísticas → Tipo de cambio de
-- referencia (SMC), one `.xls` workbook per quarter (`2_1_2{a,b,c,d}{YY}_smc.xls`).
-- Layout (verified against the Q3/Q4 2026 files):
--   * one worksheet per operation day, named `ddmmyyyy`;
--   * `D5` = "Fecha Valor: dd/mm/yyyy" — the date the rate applies from;
--     used as `published_at`, same convention as the live scraper;
--   * row 9 = headers: Moneda/País | Compra (BID) | Venta (ASK) (US$) |
--     Compra (BID) | Venta (ASK) (Bs./M.E.);
--   * one row per currency from row 11, ISO code in column B;
--   * footer starting with "NOTA:" in column B.
--
-- The rate published on the BCV homepage is column G, `Venta (ASK)` in
-- Bs./M.E. (USD 871.3689 for fecha valor 05/10/2026 in both sources).
-- The workbook lists ~25 currencies; rows outside `provider_currencies`
-- are skipped (`on_unknown = skip`).
--
-- Fixture + tests: `tests/fixtures/bcv/historical/v1/`,
-- `src/importer/native_parser.rs`, `src/importer/integration_tests.rs`.

SET search_path TO app, public;

INSERT INTO bulk_format_versions (providers_id, version_label, introduced_date, spec)
SELECT
    p.providers_id,
    'v1',
    DATE '2020-01-01',
    '{
        "format_label": "BCV — Tipo de Cambio de Referencia SMC (XLS trimestral, una hoja por día)",
        "format_url": "https://www.bcv.org.ve/estadisticas/tipo-cambio-de-referencia-smc",
        "notes": "published_at = Fecha Valor (D5) a las 00:00 America/Caracas. Tasa = Venta (ASK) Bs./M.E.",
        "container": "spreadsheet",
        "sheets": "all",
        "header_row": 9,
        "skip_rows": 1,
        "timezone": "America/Caracas",
        "published_at_cell": {"cell": "D5", "format": "Fecha Valor: %d/%m/%Y"},
        "stop_when": {"position": 2, "prefix": "NOTA"},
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
