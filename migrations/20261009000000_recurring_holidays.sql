-- Annual recurrence for holidays (ADR 0013, follow-up "feriados como
-- servicio"). Mirrors the ERP model (`is_recurring` / `recurrence_type`) so
-- fixed holidays and the Easter-based ones (Carnaval, Semana Santa) are
-- seeded once instead of every year.
--
--   recurrence_type = 'none'          → one dated holiday (decrees, one-offs).
--   recurrence_type = 'yearly_fixed'  → same month/day every year from
--                                       YEAR(holiday_date).
--   recurrence_type = 'easter_offset' → Easter Sunday + easter_offset_days
--                                       every year from YEAR(holiday_date).
--   recurrence_until (optional)       → last date the rule applies.
--
-- A dated row that is not active (`is_active = false` or status 'moved' /
-- 'inactive') cancels the recurring occurrence on that date — a decree that
-- moves one year's holiday adds that row plus an active one on the new date.
-- Expansion happens in the API (`src/providers/holidays.rs`).

SET search_path TO app, public;

CREATE TYPE holidays_recurrence AS ENUM ('none', 'yearly_fixed', 'easter_offset');

ALTER TABLE holidays
    ADD COLUMN recurrence_type    holidays_recurrence NOT NULL DEFAULT 'none',
    ADD COLUMN easter_offset_days SMALLINT,
    ADD COLUMN recurrence_until   DATE,
    ADD CONSTRAINT holidays_easter_offset_chk
        CHECK ((recurrence_type = 'easter_offset') = (easter_offset_days IS NOT NULL)),
    ADD CONSTRAINT holidays_recurrence_until_chk
        CHECK (recurrence_until IS NULL OR (recurrence_type <> 'none' AND recurrence_until >= holiday_date));

CREATE INDEX idx_holidays_recurring ON holidays(countries_id) WHERE recurrence_type <> 'none';

-- VE: turn the 2025 rows into the rules and drop the 2026/2027 copies the
-- rules now produce. Rows an admin added or edited (other names/dates) are
-- left alone.
WITH ve AS (SELECT countries_id FROM countries WHERE code = 'VE'),
rules(name, recurrence_type, easter_offset_days) AS (
    VALUES
        ('Año Nuevo',                      'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Lunes de Carnaval',              'easter_offset'::holidays_recurrence, -48::SMALLINT),
        ('Martes de Carnaval',             'easter_offset'::holidays_recurrence, -47::SMALLINT),
        ('Jueves Santo',                   'easter_offset'::holidays_recurrence,  -3::SMALLINT),
        ('Viernes Santo',                  'easter_offset'::holidays_recurrence,  -2::SMALLINT),
        ('Declaración de Independencia',   'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Día del Trabajador',             'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Batalla de Carabobo',            'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Día de la Independencia',        'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Natalicio de Simón Bolívar',     'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Día de la Resistencia Indígena', 'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT),
        ('Navidad',                        'yearly_fixed'::holidays_recurrence,  NULL::SMALLINT)
),
promoted AS (
    UPDATE holidays h
    SET recurrence_type    = r.recurrence_type,
        easter_offset_days = r.easter_offset_days
    FROM rules r, ve
    WHERE h.countries_id = ve.countries_id
      AND h.name = r.name
      AND EXTRACT(YEAR FROM h.holiday_date) = 2025
      AND h.is_active
      AND h.status = 'active'
    RETURNING h.name
)
DELETE FROM holidays h
USING ve
WHERE h.countries_id = ve.countries_id
  AND h.recurrence_type = 'none'
  AND EXTRACT(YEAR FROM h.holiday_date) IN (2026, 2027)
  AND h.is_active
  AND h.status = 'active'
  AND h.name IN (SELECT name FROM promoted);
