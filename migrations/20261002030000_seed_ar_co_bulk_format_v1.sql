-- Seed: native bulk formats v1 for BCRA (AR) and Banrep (CO). Same engine
-- as BCV (`src/importer/native_parser.rs`) — only the declarative spec
-- differs. Live providers and these files describe the same series with the
-- same `published_at` convention, so imported history and scheduled fetches
-- deduplicate against each other.
--
-- Mexico has no native format yet: Banxico's official exports require an
-- API token and could not be verified; use the generic CSV importer.
--
-- Fixtures + tests: `tests/fixtures/{ar/bcra,co/banrep}/historical/v1/`,
-- `src/importer/integration_tests.rs`.

SET search_path TO app, public;



-- =====================================================================
-- ar_bcra v1 — Comunicación "A" 3500 (`com3500.xls`)
-- =====================================================================
-- Download: https://www.bcra.gob.ar/Pdfs/PublicacionesEstadisticas/com3500.xls
-- Sheet 1 "TCR diario y TCNPM": headers in row 4, date cells in column C,
-- wholesale reference rate (pesos per dollar) in D, monthly average in F
-- (only on month ends — ignored). One row per business day since 2002.

INSERT INTO bulk_format_versions (providers_id, version_label, introduced_date, spec)
SELECT
    p.providers_id,
    'v1',
    DATE '2002-03-04',
    '{
        "format_label": "BCRA — Tipo de Cambio de Referencia Com. A 3500 (com3500.xls)",
        "format_url": "https://www.bcra.gob.ar/Pdfs/PublicacionesEstadisticas/com3500.xls",
        "notes": "published_at = Fecha a las 00:00 America/Argentina/Buenos_Aires (igual que el provider en vivo).",
        "container": "spreadsheet",
        "sheets": "first",
        "header_row": 4,
        "timezone": "America/Argentina/Buenos_Aires",
        "columns": [
            {"position": 3, "source_name": "Fecha", "type": "date", "maps_to": "published_at", "required": true},
            {"position": 4, "source_name": "Tipo de Cambio de Referencia - en Pesos - por Dólar", "type": "decimal", "maps_to": "rate[currency=USD]", "required": true},
            {"position": 6, "source_name": "Tipo de Cambio Nominal Promedio Mensual", "type": "ignored"}
        ]
    }'::jsonb
FROM providers p
WHERE p.code = 'ar_bcra'
ON CONFLICT (providers_id, version_label) DO NOTHING;



-- =====================================================================
-- co_banrep v1 — datos.gov.co "TRM histórica" CSV export
-- =====================================================================
-- Download: https://www.datos.gov.co/resource/32sa-8pi3.csv (add `$limit`
-- for the full history). Columns: valor, unidad (always COP),
-- vigenciadesde, vigenciahasta.

INSERT INTO bulk_format_versions (providers_id, version_label, introduced_date, spec)
SELECT
    p.providers_id,
    'v1',
    DATE '1991-11-27',
    '{
        "format_label": "TRM histórica — export CSV de datos.gov.co (32sa-8pi3)",
        "format_url": "https://www.datos.gov.co/resource/32sa-8pi3.csv",
        "notes": "published_at = vigenciadesde a las 00:00 America/Bogota (igual que el provider en vivo).",
        "container": "delimited",
        "encoding": "utf-8",
        "delimiter": ",",
        "header_row": 1,
        "timezone": "America/Bogota",
        "columns": [
            {"position": 1, "source_name": "valor", "type": "decimal", "maps_to": "rate[currency=USD]", "required": true},
            {"position": 2, "source_name": "unidad", "type": "string"},
            {"position": 3, "source_name": "vigenciadesde", "type": "date", "format": "%Y-%m-%dT%H:%M:%S%.3f", "maps_to": "published_at", "required": true},
            {"position": 4, "source_name": "vigenciahasta", "type": "ignored"}
        ]
    }'::jsonb
FROM providers p
WHERE p.code = 'co_banrep'
ON CONFLICT (providers_id, version_label) DO NOTHING;
