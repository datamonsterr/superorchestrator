import { expect, test } from '@playwright/test'

const VIEWPORTS = [
  { name: 'desktop', width: 1440, height: 900 },
  { name: 'phone', width: 390, height: 844 },
] as const

const THEMES = ['light', 'dark'] as const

for (const vp of VIEWPORTS) {
  for (const theme of THEMES) {
    test(`/runs ${vp.name} (${vp.width}x${vp.height}) ${theme}`, async ({ page }) => {
      await page.setViewportSize({ width: vp.width, height: vp.height })
      await page.addInitScript((t) => {
        window.localStorage.setItem('so-theme', t)
      }, theme)

      await page.goto('/runs')
      await expect(page.getByRole('heading', { level: 1, name: 'Runs' })).toBeVisible()
      await expect(page.getByRole('heading', { level: 2, name: 'work/billing-service' })).toBeVisible()

      if (theme === 'dark') {
        await expect(page.locator('html')).toHaveClass(/dark/)
      } else {
        await expect(page.locator('html')).not.toHaveClass(/dark/)
      }

      // Expand the escalated billing run to verify checkpoints and evidence render cleanly.
      const detailsBtn = page.getByRole('button', { name: 'Details for stripe-webhook-sync' })
      await detailsBtn.click()
      await expect(detailsBtn).toHaveAttribute('aria-expanded', 'true')
      await expect(page.getByText('1/2 met')).toBeVisible()
      await expect(page.getByText('Verify webhook signature rotation')).toBeVisible()

      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
      expect(overflow, 'horizontal page overflow in px').toBeLessThanOrEqual(0)

      await page.screenshot({
        path: `test-results/runs-tree/${vp.name}-${theme}.png`,
        fullPage: true,
      })
    })
  }
}
