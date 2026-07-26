#!/usr/bin/env node
// Regenera la tabla de totales al inicio de cada archivo de checklist.
//
// Cada archivo en `.ai/checklists/*.md` abre con un resumen (Tareas / Hechas /
// Pendientes / % avance / Estado) entre los marcadores
// `<!-- resumen-totales:start -->` … `<!-- resumen-totales:end -->`.
// Este script recalcula esos totales desde los checkboxes reales del archivo y
// reescribe el bloque en su lugar. Es idempotente: correrlo dos veces no
// duplica nada.
//
// Uso (desde la raíz del repo):
//   node .ai/tools/insert-totals.mjs

import { readFileSync, writeFileSync, readdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'

const __dirname = dirname(fileURLToPath(import.meta.url))
const CHECKLISTS_DIR = resolve(__dirname, '..', 'checklists')

const START = '<!-- resumen-totales:start -->'
const END = '<!-- resumen-totales:end -->'

const ESTADO = {
  'fase-1-free-functional-api': '🟡 En progreso',
  'fase-2-web-frontend-ads': '🔲 Por iniciar',
  'fase-3-mobile-app-ads': '🔲 Por iniciar',
  'fase-4-auth-limites': '🔲 Por iniciar',
  'fase-5-plan-pro-flat': '🔲 Por iniciar',
  'fase-6-descuentos-ciclo': '🔲 Por iniciar',
  'fase-7-tarifa-developer': '🔲 Por iniciar',
  'fase-8-adfree-plugins-obs': '🔲 Por iniciar',
  'cross-cutting': '🔴 Pendiente',
  'vertical-1-persistencia-y-providers': '🟡 En curso',
  'vertical-2-cache-scheduler-importer': '🟡 En curso',
  'vertical-3-auth-y-quotas': '🔲 Por iniciar',
  'vertical-4-billing-y-suscripciones': '🔲',
  'vertical-5-plugins-y-distribuciones': '🔲',
  'vertical-6-webhooks-y-alertas': '🔲',
  'vertical-7-clientes-web-mobile': '🔲',
  'vertical-8-observabilidad-y-ops': '🟡 Parcial',
}

function band(pct, done) {
  if (done === 0) return '🔲'
  if (pct === 100) return '✅ Completa'
  if (pct >= 50) return '🟡'
  if (pct >= 10) return '🟠'
  return '🔴'
}

function block(done, open, estado) {
  const total = done + open
  const pct = total > 0 ? Math.round((100 * done) / total) : 0
  return [
    START,
    '| Tareas | Hechas | Pendientes | % avance | Estado |',
    '|---|---|---|---|---|',
    `| ${total} | ${done} | ${open} | ${pct}% | ${estado} |`,
    END,
  ].join('\n')
}

let touched = 0
for (const file of readdirSync(CHECKLISTS_DIR).filter((f) => f.endsWith('.md')).sort()) {
  const key = file.replace(/\.md$/, '')
  const path = resolve(CHECKLISTS_DIR, file)
  let src = readFileSync(path, 'utf8')

  const done = (src.match(/^- \[x\]/gm) || []).length
  const open = (src.match(/^- \[ \]/gm) || []).length
  const total = done + open

  const pct = total > 0 ? Math.round((100 * done) / total) : 0
  const estado = ESTADO[key] ?? band(pct, done)
  const blk = block(done, open, estado)

  if (src.includes(START)) {
    src = src.replace(new RegExp(`${START}[\\s\\S]*?${END}`), blk)
  } else {
    const lines = src.split('\n')
    let idx = lines.findIndex((l) => /^## /.test(l))
    if (idx === -1) idx = lines.findIndex((l) => /^- \[[ x]\]/.test(l))
    if (idx === -1) {
      console.log(`skip (sin ancla de inserción): ${file}`)
      continue
    }
    lines.splice(idx, 0, blk, '')
    src = lines.join('\n')
  }

  writeFileSync(path, src, 'utf8')
  console.log(`ok: ${file}  → ${done}/${total} (${pct}%)`)
  touched++
}
console.log(`\n${touched} archivos actualizados.`)
