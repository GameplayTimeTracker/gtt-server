// `pnpm lint:templates`: runs the template, script and style checks of @gtt/ui (ADR 0011) on apps/.
//
// @gtt/ui comes from the desktop repository as a git dependency, so its TypeScript sits inside
// node_modules, where Node refuses to strip types. Vite's module runner transforms it instead.
import { createRequire } from 'node:module'

const require = createRequire(new URL('../apps/cloud-web/package.json', import.meta.url))
const { runnerImport } = await import(require.resolve('vite'))
// `build/no-raw-html` is exported; the checker sits next to it.
const checker = require
  .resolve('@gtt/ui/build/no-raw-html')
  .replace(/no-raw-html\.ts$/, 'check-templates.ts')
const { module } = await runnerImport(checker)

const dirs = process.argv.length > 2 ? process.argv.slice(2) : ['apps']
const problems = module.checkTree(process.cwd(), dirs)
for (const p of problems) console.error(`${p.file}:${p.line}: ${p.message}`)
if (problems.length > 0) {
  console.error(
    `\n${problems.length} problem(s). See docs/decisions/0011-raw-html-check-in-vue-compiler.md.`,
  )
  process.exit(1)
}
console.log('lint:templates: no problems')
