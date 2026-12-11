import { expect, test } from "./fixtures";
import { tryLaunchSecondInstance } from "./native-app";

/**
 * Two processes must never own the tray, scheduler and SQLite file at the
 * same time. The single-instance plugin forwards the second launch to the
 * running instance and exits the newcomer; the first instance stays alive
 * and keeps serving its dashboard.
 */
test("a second launch hands off to the running instance and exits", async ({ app }) => {
  const second = await tryLaunchSecondInstance(app.dirs);
  expect(
    second.exited,
    `the second process did not exit within the window:\n${second.output}`,
  ).toBe(true);
  expect(second.code, `the handoff must be a clean exit:\n${second.output}`).toBe(0);
  expect(app.process.exitCode, "the first instance must keep running").toBeNull();
  await expect(app.page.getByRole("heading", { level: 1 })).toBeVisible();
});