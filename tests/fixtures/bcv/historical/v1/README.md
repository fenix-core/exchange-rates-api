# Fixture — BCV "Tipo de Cambio de Referencia" (formato nativo v1)

`2_1_2d26_smc.xls` reproduce el layout del archivo trimestral oficial del BCV
(Estadísticas → Tipo de cambio de referencia SMC, `2_1_2d26_smc.xls`, 4º
trimestre 2026): una hoja por día de operación (`ddmmyyyy`), `Fecha Valor`
en `D5`, encabezados en la fila 9 y una fila por moneda desde la 11.

Los valores son los publicados para las fechas valor 02/10/2026 y
05/10/2026. El archivo se regeneró con LibreOffice a partir de los valores
de las celdas, sin los metadatos del documento original (autor, etc.).

Spec que lo interpreta: seed `bulk_format_versions` `ve_bcv` / `v1`.
