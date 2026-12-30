import assert from 'node:assert/strict'
import test from 'node:test'

test('browser load cannot scan diagram containers while the ELK import is pending', async (t) => {
  const previousWindow = globalThis.window
  const previousDocument = globalThis.document
  const scan = t.mock.fn(() => [])
  globalThis.window = new EventTarget()
  globalThis.document = { querySelectorAll: scan }
  const pageLoad = () => window.dispatchEvent(new Event('load'))
  t.after(() => {
    globalThis.window = previousWindow
    globalThis.document = previousDocument
  })

  const { default: mermaid } = await import('mermaid')
  // The npm build defaults to manual rendering. Exercise an enabled scanner first.
  mermaid.initialize({ startOnLoad: true })
  pageLoad()
  assert.equal(scan.mock.callCount(), 1)
  assert.equal(scan.mock.calls[0].arguments[0], '.mermaid')
  scan.mock.resetCalls()

  const { prepareMermaid } = await import('../../docs/.vitepress/theme/mermaid-runtime.mjs')

  let releaseLayouts
  let layoutsRequested
  const layoutsPending = new Promise(resolve => { releaseLayouts = resolve })
  const requestObserved = new Promise(resolve => { layoutsRequested = resolve })
  const preparation = prepareMermaid(() => { layoutsRequested(); return layoutsPending })
  await requestObserved
  pageLoad()
  assert.equal(scan.mock.callCount(), 0, 'load must not parse empty component containers')

  releaseLayouts(await import('@mermaid-js/layout-elk'))
  await preparation
  pageLoad()
  assert.equal(scan.mock.callCount(), 0, 'components remain the only diagram renderer')
})
