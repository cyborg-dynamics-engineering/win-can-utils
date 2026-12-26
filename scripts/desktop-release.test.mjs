import { strict as assert } from 'node:assert';
import { createHash, generateKeyPairSync, verify } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { assemble, assets, targets } from './desktop-release.mjs';

const version = '0.2.2';
const names = [
  'cyder-can-utils-0.2.2-macos-aarch64.pkg',
  'cyder-can-utils-0.2.2-macos-aarch64.tar.gz',
  'cyder-can-utils-0.2.2-macos-x86_64.pkg',
  'cyder-can-utils-0.2.2-macos-x86_64.tar.gz',
  'cyder-can-utils-0.2.2-windows-x86_64.msi',
  'cyder-can-utils-0.2.2-windows-x86_64.zip',
];

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'cyder-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  for (const name of names) writeFileSync(join(dir, name), 'sample');
  return dir;
}

function keys() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  return {
    publicKey,
    signing: {
      privateKey: privateKey.export({ format: 'pem', type: 'pkcs8' }),
      publicKey: Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('base64'),
    },
  };
}

test('exactly one installer and one portable archive per supported target', () => {
  assert.deepEqual(Object.keys(targets).flatMap(p => assets(version, p)).sort(), names);
  for (const v of ['0.02.2', '0.2.2-rc1', '0.2', '256.0.0', '1.256.0', '0.2.65536']) {
    assert.throws(() => assets(v, 'windows-x86_64'), /version/);
  }
  assert.throws(() => assets(version, 'macos-arm64'), /Unsupported/);
});

test('unsigned builds have downloadable checksums without a key', t => {
  const dir = fixture(t);
  const digest = createHash('sha256').update('sample').digest('hex');
  assemble(dir, version);
  assert.equal(readFileSync(join(dir, 'SHA256SUMS'), 'utf8'),
    names.map(n => digest + '  ' + n + '\n').join(''));
});

test('fail closed on a wrong version, extra, missing, empty or linked assets', t => {
  const dir = fixture(t);
  const file = join(dir, names[0]);
  assert.throws(() => assemble(dir, '0.2.3'), /six desktop assets/);
  writeFileSync(join(dir, 'unexpected'), 'extra');
  assert.throws(() => assemble(dir, version), /six desktop assets/);
  unlinkSync(join(dir, 'unexpected'));
  unlinkSync(file);
  assert.throws(() => assemble(dir, version), /six desktop assets/);
  writeFileSync(file, '');
  assert.throws(() => assemble(dir, version), /Invalid release file/);
  unlinkSync(file);
  symlinkSync(join(dir, names[1]), file);
  assert.throws(() => assemble(dir, version), /Invalid release file/);
});

test('signatures bind file names and bytes and reject the wrong key', t => {
  const dir = fixture(t);
  const { signing, publicKey } = keys();
  assert.throws(() => assemble(dir, version, { ...signing, publicKey: keys().signing.publicKey }), /match/);
  assemble(dir, version, signing);
  for (const name of names) {
    const sig = readFileSync(join(dir, name + '.sig'));
    const payload = (file, data) => Buffer.from(
      file + '\n' + createHash('sha256').update(data).digest('base64') + '\n');
    assert.equal(sig.length, 64);
    assert(verify(null, payload(name, 'sample'), publicKey, sig));
    assert(!verify(null, payload(name + 'x', 'sample'), publicKey, sig));
    assert(!verify(null, payload(name, 'changed'), publicKey, sig));
  }
});
