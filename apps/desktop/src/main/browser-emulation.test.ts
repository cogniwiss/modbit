import { test } from "node:test";
import assert from "node:assert/strict";
import { afterTurn, agentMayEmulate, fitScale, parseDevice, type Emulation } from "./browser-emulation.ts";

const phone = { width: 390, height: 844, device_scale_factor: 3, mobile: true };
const agent: Emulation = { ...phone, by: "AGENT" };
const user: Emulation = { ...phone, by: "USER" };

test("PX-073: the agent neither replaces nor resets an emulation the person set; it may change its own", () => {
  assert.deepEqual(agentMayEmulate(null), { ok: true });
  assert.deepEqual(agentMayEmulate(agent), { ok: true });
  const v = agentMayEmulate(user);
  assert.equal(v.ok, false);
  assert.equal(v.ok ? "" : v.code, "EMULATION_HELD_BY_USER");
});

test("PX-073: the end of a turn drops the agent's emulation and leaves the person's", () => {
  assert.equal(afterTurn(agent), null);
  assert.equal(afterTurn(user), user);
  assert.equal(afterTurn(null), null);
});

test("PX-073: a device is taken only whole and within its bounds", () => {
  assert.deepEqual(parseDevice({ ...phone, userAgent: "x" }), phone, "nothing else comes with it");
  for (const bad of [null, 1, {}, { ...phone, width: 239 }, { ...phone, height: 2561 }, { ...phone, width: 390.5 }, { ...phone, device_scale_factor: 0 }, { ...phone, device_scale_factor: 4 }, { ...phone, mobile: "yes" }, { ...phone, width: Number.NaN }]) assert.equal(parseDevice(bad), null, JSON.stringify(bad));
});

test("PX-073: an emulated page is fitted inside the view and never enlarged", () => {
  assert.equal(fitScale(phone, { width: 1024, height: 844 }), 1);
  assert.equal(fitScale(phone, { width: 1024, height: 422 }), 0.5);
  assert.equal(fitScale({ ...phone, width: 2048, height: 600 }, { width: 1024, height: 768 }), 0.5);
  assert.equal(fitScale(phone, { width: 0, height: 0 }), 1);
});
