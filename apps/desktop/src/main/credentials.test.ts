import assert from "node:assert/strict";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { answerWithin, CredentialStore, originOf, type SecretCrypto } from "./credentials.ts";

/** A reversible stand-in for safeStorage: the store's rules are what is under test. */
const fake: SecretCrypto = {
  available: async () => true,
  encrypt: async (p) => `enc:${Buffer.from(p).toString("base64")}`,
  decrypt: async (c) => ({ plain: Buffer.from(c.slice(4), "base64").toString(), stale: false }),
};
const newFile = () => join(mkdtempSync(join(tmpdir(), "modbit-cred-")), "credentials.enc");

test("M7.8: a credential binds to an exact http(s) origin; a handle goes out, the secret only to a fill at that origin", async () => {
  const store = new CredentialStore(join(mkdtempSync(join(tmpdir(), "modbit-cred-")), "credentials.enc"), fake);
  const c = await store.add("Fixture login", "https://app.test:8443", "ada@example.test", "hunter2");
  assert.match(c.handle, /^cred_[0-9a-f]{12}$/);
  assert.deepEqual({ label: c.label, origin: c.origin, username: c.username, persisted: c.persisted }, { label: "Fixture login", origin: "https://app.test:8443", username: "ada@example.test", persisted: true });
  assert.ok(!JSON.stringify(store.list()).includes("hunter2"));
  assert.equal(await store.secretFor(c.handle, "https://app.test:8443"), "hunter2");
  assert.equal(await store.secretFor(c.handle, "https://evil.test"), null);
  assert.equal(await store.secretFor(c.handle, "http://app.test:8443"), null);
  assert.equal(await store.secretFor("cred_000000000000", "https://app.test:8443"), null);
  await assert.rejects(store.add("x", "https://app.test/login", "u", "s"), /BAD_ORIGIN/);
  await assert.rejects(store.add("x", "file:///etc", "u", "s"), /BAD_ORIGIN/);
  await assert.rejects(store.add("x", "https://app.test", "u", ""), /BAD_SECRET/);
  assert.equal(store.remove(c.handle), true);
  assert.equal(store.remove(c.handle), false);
  assert.deepEqual(store.list(), []);
});

test("M7.8: without OS encryption the secret stays in memory only, and the handle says so", async () => {
  const store = new CredentialStore(join(mkdtempSync(join(tmpdir(), "modbit-cred-")), "credentials.enc"), { ...fake, available: async () => false });
  const c = await store.add("Local", "http://127.0.0.1:3000", "u", "s3cret-value");
  assert.equal(c.persisted, false);
  assert.deepEqual(store.list(), [{ handle: c.handle, label: "Local", origin: "http://127.0.0.1:3000", username: "u", persisted: false }]);
  assert.equal(await store.secretFor(c.handle, "http://127.0.0.1:3000"), "s3cret-value");
});

test("M7.8: an origin is scheme, host and port only", () => {
  assert.equal(originOf("https://App.Test:8443/login?x=1#f"), "https://app.test:8443");
  assert.equal(originOf("http://127.0.0.1:3000/"), "http://127.0.0.1:3000");
  assert.equal(originOf("file:///etc/hosts"), null);
  assert.equal(originOf("nope"), null);
});

test("a stored secret is scrubbed after a restart once unlocked, and is out of custody when removed", async () => {
  const file = newFile();
  const c = await new CredentialStore(file, fake).add("Login", "https://app.test", "ada", "hunter2");
  const reopened = new CredentialStore(file, fake);
  await reopened.unlock();
  assert.deepEqual(reopened.secretValues(), ["hunter2"]);
  reopened.remove(c.handle);
  assert.deepEqual(reopened.secretValues(), []);
});

test("a credential removed while it is being read is neither returned nor kept", async () => {
  const file = newFile();
  const c = await new CredentialStore(file, fake).add("Login", "https://app.test", "ada", "hunter2");
  let release = () => {};
  const gate = new Promise<void>((r) => (release = r));
  const store = new CredentialStore(file, { ...fake, decrypt: async (x) => (await gate, fake.decrypt(x)) });
  const reading = store.secretFor(c.handle, "https://app.test");
  store.remove(c.handle);
  release();
  assert.equal(await reading, null);
  assert.deepEqual(store.secretValues(), []);
});

test("two credentials added at once are both kept", async () => {
  const store = new CredentialStore(newFile(), fake);
  await Promise.all([store.add("A", "https://a.test", "u", "one"), store.add("B", "https://b.test", "u", "two")]);
  assert.deepEqual(store.list().map((c) => c.label).sort(), ["A", "B"]);
});

test("a secret under a rotated key is encrypted again; one that cannot be read yet is read by a later unlock", async () => {
  const file = newFile();
  await new CredentialStore(file, fake).add("Login", "https://app.test", "ada", "hunter2");
  let fail = true;
  const store = new CredentialStore(file, {
    ...fake,
    encrypt: async (p) => `new:${Buffer.from(p).toString("base64")}`,
    decrypt: async (x) => {
      if (fail) throw new Error("temporarily unavailable");
      return { ...(await fake.decrypt(x)), stale: true };
    },
  });
  await store.unlock();
  assert.deepEqual(store.secretValues(), []);
  fail = false;
  await store.unlock();
  assert.deepEqual(store.secretValues(), ["hunter2"]);
  assert.match(readFileSync(file, "utf8"), /"secretCiphertext":"new:/);
});

test("a keychain that does not answer holds up nothing that only reports its state", async () => {
  const never = new Promise<boolean>(() => {});
  assert.equal(await answerWithin(never, 20, false), false);
  assert.equal(await answerWithin(Promise.resolve(true), 1000, false), true);
  assert.equal(await answerWithin(Promise.reject(new Error("locked")), 1000, false), false);
});
