import { expect, test } from '@playwright/test'
import { existsSync, statSync } from 'node:fs'
import { resolve } from 'node:path'

const enabled = !!process.env.SCREENSHOTS
const output = (name: string) => resolve(process.cwd(), '..', 'docs', 'img', name)

async function meanLuminance(page: import('@playwright/test').Page, dataUrl: string) {
  return page.evaluate(async (src) => {
    const image = new Image()
    image.src = src
    await image.decode()
    const canvas = document.createElement('canvas')
    canvas.width = image.width
    canvas.height = image.height
    const context = canvas.getContext('2d')!
    context.drawImage(image, 0, 0)
    const { data } = context.getImageData(0, 0, image.width, image.height)
    let total = 0
    for (let i = 0; i < data.length; i += 4) {
      total += 0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2]
    }
    return total / (data.length / 4)
  }, dataUrl)
}

test('captures current light and dark web screenshots', async ({ browser }) => {
  test.setTimeout(120_000)
  test.skip(!enabled, 'run with SCREENSHOTS=1')
  const viewport = { width: 1440, height: 900 }
  const lightContext = await browser.newContext({ viewport, colorScheme: 'light' })
  const lightPage = await lightContext.newPage()
  await lightPage.addInitScript(() => localStorage.setItem('so-theme', 'light'))
  await lightPage.goto('/dashboard')
  await expect(lightPage.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible()
  await expect(lightPage.getByRole('row', { name: /codex-acc1/ }).first()).toBeVisible()
  const lightImage = await lightPage.screenshot({ path: output('web-dashboard.png') })
  const lightLuminance = await meanLuminance(lightPage, `data:image/png;base64,${lightImage.toString('base64')}`)

  const darkContext = await browser.newContext({ viewport, colorScheme: 'dark' })
  const darkPage = await darkContext.newPage()
  await darkPage.addInitScript(() => localStorage.setItem('so-theme', 'dark'))
  await darkPage.goto('/dashboard')
  await expect(darkPage.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible()
  await expect(darkPage.getByRole('row', { name: /codex-acc1/ }).first()).toBeVisible()
  const darkImage = await darkPage.screenshot({ path: output('web-dashboard-dark.png') })
  const darkLuminance = await meanLuminance(darkPage, `data:image/png;base64,${darkImage.toString('base64')}`)

  for (const [route, file, ready] of [
    ['/sessions', 'web-sessions.png', /claude-code/],
    ['/accounts', 'web-accounts.png', /agy-acc1/],
    ['/routing', 'web-levels.png', /Level complex/],
  ] as const) {
    await lightPage.goto(route)
    if (route === '/routing') await expect(lightPage.getByRole('region', { name: ready })).toBeVisible()
    else await expect(lightPage.getByRole('row', { name: ready }).first()).toBeVisible()
    await lightPage.screenshot({ path: output(file) })
  }
  await lightPage.goto('/routing')
  const insights = lightPage.getByRole('region', { name: 'Insights', exact: true })
  await expect(insights.getByText('Refactor the session store to stream events')).toBeVisible()
  await lightPage.screenshot({ path: output('web-insights.png') })
  await lightContext.close()
  await darkContext.close()

  const files = ['web-dashboard.png', 'web-dashboard-dark.png', 'web-sessions.png', 'web-accounts.png', 'web-levels.png', 'web-insights.png']
  for (const file of files) {
    expect(existsSync(output(file)), `${file} exists`).toBe(true)
    expect(statSync(output(file)).size, `${file} is under 400 KB`).toBeLessThan(400 * 1024)
  }
  expect(lightLuminance, `light mean luminance ${lightLuminance}`).toBeGreaterThan(180)
  expect(darkLuminance, `dark mean luminance ${darkLuminance}`).toBeLessThan(100)
})
