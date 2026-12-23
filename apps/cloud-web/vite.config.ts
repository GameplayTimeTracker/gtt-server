import { noRawHtml } from '@gtt/ui/build/no-raw-html'
import vue from '@vitejs/plugin-vue'
import svgLoader from 'vite-svg-loader'
import { configDefaults, defineConfig } from 'vitest/config'

export default defineConfig({
  plugins: [
    // Rejects raw-HTML template constructs at compile time (ADR 0011).
    vue({ template: { compilerOptions: { nodeTransforms: [noRawHtml] } } }),
    svgLoader({
      // A plain `import x from 'a.svg'` yields a URL; icons opt in with `?component`.
      defaultImport: 'url',
      svgo: true,
      svgoConfig: {
        plugins: [
          {
            name: 'preset-default',
            params: { overrides: { removeViewBox: false } },
          },
        ],
      },
    }),
  ],

  test: {
    // A test file that needs no page says `@vitest-environment node` in its first line: jsdom takes long to start.
    environment: 'jsdom',
    // Loads jsdom once per worker, not once per file. Each file still has its own context.
    pool: 'vmForks',
    // A worker above this starts again: contexts that are done can keep memory.
    vmMemoryLimit: '512MB',
    // Only a guard against a test that hangs. The default of 5 s also stops good tests on a busy machine.
    testTimeout: 20_000,
    hookTimeout: 20_000,
    // The screenshot tests run in Playwright (playwright.config.ts), not here.
    exclude: [...configDefaults.exclude, 'e2e/**'],
  },
})
