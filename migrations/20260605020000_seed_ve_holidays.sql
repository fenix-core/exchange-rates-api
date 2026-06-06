-- Seed: Venezuelan public holidays for 2025-2027 (3 years).
--
-- These are the 12 fixed "feriados nacionales" listed in LOTTT Article 184
-- (Ley Orgánica del Trabajo, los Trabajadores y las Trabajadoras) — the
-- days on which banks close. The `validity_rule` engine consumes them via
-- the BCV provider's `holidays_calendar = 'VE'` + `holiday_behavior =
-- 'shift_forward'` (see `20260605000000_seed_ve_catalog.sql` and spec 13):
-- when a published rate's `valid_from` falls on one of these dates, the
-- engine shifts it to the next business day so the rate doesn't "kick in"
-- on a day banks are closed.
--
-- Variable dates (Carnaval, Semana Santa) are computed from Easter via
-- Meeus's algorithm and listed explicitly per year — easier to audit one
-- row per holiday than to ship a date function nobody can verify at a
-- glance. Easter reference dates: 2025-04-20, 2026-04-05, 2027-03-28.
--   Lunes/Martes de Carnaval = Easter - 48 / - 47 days
--   Jueves/Viernes Santo     = Easter -  3 / -  2 days
--
-- Domingos are NOT seeded — they are a weekly recurrence already handled
-- by the validity_rule engine through day-of-week matching, not a
-- per-date lookup.
--
-- Year-specific presidential decrees (e.g. 24/12, 31/12) are also out of
-- scope — these vary every year and are added with their own seed
-- migration when announced.
--
-- All inserts are idempotent via the `UNIQUE (countries_id, holiday_date)`
-- constraint on `holidays` (migration 20260513025710), so re-running this
-- migration is a no-op.

SET search_path TO app, public;

WITH ve_holidays(holiday_date, name) AS (
    VALUES
        -- 2025
        (DATE '2025-01-01', 'Año Nuevo'),
        (DATE '2025-03-03', 'Lunes de Carnaval'),
        (DATE '2025-03-04', 'Martes de Carnaval'),
        (DATE '2025-04-17', 'Jueves Santo'),
        (DATE '2025-04-18', 'Viernes Santo'),
        (DATE '2025-04-19', 'Declaración de Independencia'),
        (DATE '2025-05-01', 'Día del Trabajador'),
        (DATE '2025-06-24', 'Batalla de Carabobo'),
        (DATE '2025-07-05', 'Día de la Independencia'),
        (DATE '2025-07-24', 'Natalicio de Simón Bolívar'),
        (DATE '2025-10-12', 'Día de la Resistencia Indígena'),
        (DATE '2025-12-25', 'Navidad'),

        -- 2026
        (DATE '2026-01-01', 'Año Nuevo'),
        (DATE '2026-02-16', 'Lunes de Carnaval'),
        (DATE '2026-02-17', 'Martes de Carnaval'),
        (DATE '2026-04-02', 'Jueves Santo'),
        (DATE '2026-04-03', 'Viernes Santo'),
        (DATE '2026-04-19', 'Declaración de Independencia'),
        (DATE '2026-05-01', 'Día del Trabajador'),
        (DATE '2026-06-24', 'Batalla de Carabobo'),
        (DATE '2026-07-05', 'Día de la Independencia'),
        (DATE '2026-07-24', 'Natalicio de Simón Bolívar'),
        (DATE '2026-10-12', 'Día de la Resistencia Indígena'),
        (DATE '2026-12-25', 'Navidad'),

        -- 2027
        (DATE '2027-01-01', 'Año Nuevo'),
        (DATE '2027-02-08', 'Lunes de Carnaval'),
        (DATE '2027-02-09', 'Martes de Carnaval'),
        (DATE '2027-03-25', 'Jueves Santo'),
        (DATE '2027-03-26', 'Viernes Santo'),
        (DATE '2027-04-19', 'Declaración de Independencia'),
        (DATE '2027-05-01', 'Día del Trabajador'),
        (DATE '2027-06-24', 'Batalla de Carabobo'),
        (DATE '2027-07-05', 'Día de la Independencia'),
        (DATE '2027-07-24', 'Natalicio de Simón Bolívar'),
        (DATE '2027-10-12', 'Día de la Resistencia Indígena'),
        (DATE '2027-12-25', 'Navidad')
)
INSERT INTO holidays (countries_id, holiday_date, name)
SELECT (SELECT countries_id FROM countries WHERE code = 'VE'),
       holiday_date,
       name
FROM ve_holidays
ON CONFLICT (countries_id, holiday_date) DO NOTHING;
