/**
 * M7.8 (docs/22 "Credentials"): the credential broker. A login credential
 * the person adds lives in Electron main's custody — the secret encrypted
 * by `safeStorage` (Keychain / DPAPI / libsecret) and only its ciphertext
 * on disk, under the app's data directory with owner-only permissions —
 * bound to one origin. What leaves this module is a handle (`cred_…`), a
 * label, the origin and the account name: the Core and the model see
 * those; the renderer sees those; the value is read back only by
 * `BrowserHost` to fill a field of a page at the bound origin, and it is
 * never logged, returned or put on the wire.
 *
 * The operating system's encryption is asynchronous. `unlock` reads what is
 * stored into this process's memory, and the browser host awaits it before a
 * page exists, so scrubbing what a page logs never has to wait for a secret.
 */
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";

export type CredentialHandle = { handle: string; label: string; origin: string; username: string; persisted: boolean };
type StoredCredential = { handle: string; label: string; origin: string; username: string; secretCiphertext: string };

/** `scheme://host[:port]`, lower-case, of an http(s) URL; null otherwise. */
export function originOf(url: string): string | null {
  try {
    const u = new URL(url);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    return `${u.protocol}//${u.host}`.toLowerCase();
  } catch {
    return null;
  }
}

/** `stale`: the operating system's key was rotated, so the value should be encrypted again. */
export type Decrypted = { plain: string; stale: boolean };
export type SecretCrypto = { available(): Promise<boolean>; encrypt(plain: string): Promise<string>; decrypt(cipher: string): Promise<Decrypted> };

/**
 * What `ask` answers within `ms`, else `otherwise`. The operating system may hold its answer back for as long as a question of
 * its own is on screen (the macOS keychain asking for access); what only reports the keychain's state does not wait for that.
 * A rejection is `otherwise` too.
 */
export async function answerWithin<T>(ask: Promise<T>, ms: number, otherwise: T): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<T>((done) => {
    timer = setTimeout(() => done(otherwise), ms);
  });
  try {
    return await Promise.race([ask, late]);
  } catch {
    return otherwise;
  } finally {
    clearTimeout(timer);
  }
}

export class CredentialStore {
  /** Ciphertext records on disk; secrets in memory only when the OS offers no encryption. */
  private readonly memoryOnly = new Map<string, string>();
  /** Stored secrets read back this run, by handle. */
  private readonly unlocked = new Map<string, string>();
  private readonly memoryMeta = new Map<string, { label: string; origin: string; username: string }>();
  private readonly file: string;
  private readonly crypto: SecretCrypto;

  constructor(file: string, crypto: SecretCrypto) {
    this.file = file;
    this.crypto = crypto;
  }

  private load(): StoredCredential[] {
    try {
      return existsSync(this.file) ? (JSON.parse(readFileSync(this.file, "utf8")) as StoredCredential[]) : [];
    } catch {
      return [];
    }
  }

  private save(records: StoredCredential[]): void {
    writeFileSync(this.file, JSON.stringify(records), { mode: 0o600 });
  }

  /** The handles: never a secret. */
  list(): CredentialHandle[] {
    const stored = this.load().map((r) => ({ handle: r.handle, label: r.label, origin: r.origin, username: r.username, persisted: true }));
    const memory = [...this.memoryOnly.keys()].map((handle) => {
      const meta = this.memoryMeta.get(handle)!;
      return { handle, ...meta, persisted: false };
    });
    return [...stored, ...memory];
  }

  /** Add a credential bound to `origin` (an http(s) origin, exactly). The
   *  secret crosses this call once. */
  async add(label: string, origin: string, username: string, secret: string): Promise<CredentialHandle> {
    const bound = originOf(origin);
    if (bound === null || bound !== origin.trim().toLowerCase()) throw new Error(`BAD_ORIGIN: ${origin} is not an http(s) origin (scheme://host[:port])`);
    if (!label.trim()) throw new Error("BAD_LABEL: a label is required");
    if (!secret) throw new Error("BAD_SECRET: a secret is required");
    const handle = `cred_${randomBytes(6).toString("hex")}`;
    if (await this.crypto.available()) {
      const secretCiphertext = await this.crypto.encrypt(secret);
      // Read after the await: nothing another call saved meanwhile is lost.
      const records = this.load();
      records.push({ handle, label: label.trim(), origin: bound, username, secretCiphertext });
      this.save(records);
      this.unlocked.set(handle, secret);
      return { handle, label: label.trim(), origin: bound, username, persisted: true };
    }
    this.memoryOnly.set(handle, secret);
    this.memoryMeta.set(handle, { label: label.trim(), origin: bound, username });
    return { handle, label: label.trim(), origin: bound, username, persisted: false };
  }

  /** Forget a credential. */
  remove(handle: string): boolean {
    if (this.memoryOnly.delete(handle)) {
      this.memoryMeta.delete(handle);
      return true;
    }
    const records = this.load();
    const kept = records.filter((r) => r.handle !== handle);
    if (kept.length === records.length) return false;
    this.save(kept);
    this.unlocked.delete(handle);
    return true;
  }

  /** The handle's metadata, or null. */
  get(handle: string): CredentialHandle | null {
    return this.list().find((c) => c.handle === handle) ?? null;
  }

  /** Read every stored secret not read yet. One that cannot be read is left for the next call. */
  async unlock(): Promise<void> {
    const locked = this.load().filter((r) => !this.unlocked.has(r.handle));
    if (locked.length === 0 || !(await this.crypto.available().catch(() => false))) return;
    for (const r of locked) await this.read(r);
  }

  private async read(rec: StoredCredential): Promise<string | null> {
    const known = this.unlocked.get(rec.handle);
    if (known !== undefined) return known;
    let d: Decrypted;
    try {
      d = await this.crypto.decrypt(rec.secretCiphertext);
    } catch {
      return null;
    }
    const held = () => this.load().some((r) => r.handle === rec.handle);
    // Removed while it was being read: it is no longer in custody.
    if (!held()) return null;
    this.unlocked.set(rec.handle, d.plain);
    if (d.stale) {
      const secretCiphertext = await this.crypto.encrypt(d.plain).catch(() => null);
      if (secretCiphertext !== null && held()) this.save(this.load().map((r) => (r.handle === rec.handle ? { ...r, secretCiphertext } : r)));
    }
    return d.plain;
  }

  /** Every secret value in custody (stored ones once `unlock` has read them) - for the host to scrub from what a page logs (PX-121); never returned to a renderer or the Core. */
  secretValues(): string[] {
    return [...this.memoryOnly.values(), ...this.unlocked.values()];
  }

  /** The secret, for the host's fill only — and only when the page's origin
   *  is the bound one. Null when unknown, undecryptable or unbound. */
  async secretFor(handle: string, pageOrigin: string): Promise<string | null> {
    const memory = this.memoryOnly.get(handle);
    if (memory !== undefined) return this.memoryMeta.get(handle)?.origin === pageOrigin ? memory : null;
    const rec = this.load().find((r) => r.handle === handle);
    if (!rec || rec.origin !== pageOrigin) return null;
    return (await this.crypto.available().catch(() => false)) ? this.read(rec) : null;
  }
}
