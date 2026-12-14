/**
 * An open modal closes on Escape from the moment it is on screen. `/` opens the command palette through a navigation request
 * that the shell acts on in an effect, so the palette's own render is a later, non-urgent one whose passive effects React runs
 * in a task after the commit. The dialog's layer (and its blocking key scope) used to be registered in such an effect, so an
 * Escape that arrived between the palette's commit and that task found an empty layer stack and did nothing; the palette stayed
 * open. That was seen on the hosted Windows runner (CI run 48987642602, QUAL-PX-208's Shortcuts sweep, where three Escapes
 * 3–4 ms apart all landed in that gap). Here the Escape is dispatched from a mutation observer, at the palette's first commit and
 * before any of its effects can run, on the real app and Core.
 */
import { expect, test, type Page } from "@playwright/test";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { closeApp, launch, MOD } from "./support/ui-harness.ts";

/** Arms an observer that sends one Escape the moment the palette is in the DOM, then presses `key` on the document body. */
async function escapeAtFirstCommit(page: Page, key: { key: string; ctrlKey?: boolean; metaKey?: boolean }): Promise<void> {
  await page.evaluate((k) => {
    const w = window as unknown as { __raced?: string; __racer?: MutationObserver };
    delete w.__raced;
    w.__racer?.disconnect();
    w.__racer = new MutationObserver(() => {
      if (w.__raced || !document.querySelector('[data-testid="palette"]')) return;
      w.__raced = "sent";
      w.__racer?.disconnect();
      document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    w.__racer.observe(document.body, { childList: true, subtree: true });
    (document.activeElement as HTMLElement | null)?.blur?.();
    document.body.dispatchEvent(new KeyboardEvent("keydown", { ...k, bubbles: true, cancelable: true }));
  }, key);
  await expect.poll(() => page.evaluate(() => (window as unknown as { __raced?: string }).__raced)).toBe("sent");
}

test("Escape pressed the moment the command palette is on screen closes it, however it was opened (the layer is registered at commit)", async () => {
  const { app, page } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-layer-escape-")));
  try {
    await expect(page.getByTestId("goal")).toBeVisible();
    // `/` goes through the shell's navigation request: the palette's render is not the key's own.
    await escapeAtFirstCommit(page, { key: "/" });
    await expect(page.getByTestId("palette"), "Escape at the palette's first commit (opened by /) closes it").toHaveCount(0, { timeout: 5_000 });
    // Ctrl/⌘+K opens it in the key's own render.
    await escapeAtFirstCommit(page, { key: "k", ctrlKey: MOD === "Control", metaKey: MOD === "Meta" });
    await expect(page.getByTestId("palette"), "Escape at the palette's first commit (opened by mod+K) closes it").toHaveCount(0, { timeout: 5_000 });
    // And the palette still opens and closes as usual.
    await page.keyboard.press("/");
    await expect(page.getByTestId("palette")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("palette")).toHaveCount(0);
  } finally {
    await closeApp(app);
  }
});
