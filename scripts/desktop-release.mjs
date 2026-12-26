// Shared by native packaging and the manual release jobs. No npm install needed.
import { execFileSync } from 'node:child_process';
import { createHash, createPrivateKey, createPublicKey, sign, verify } from 'node:crypto';
import { lstatSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const root = dirname(dirname(fileURLToPath(import.meta.url)));
export const targets = {
  'windows-x86_64': 'x86_64-pc-windows-msvc',
  'macos-aarch64': 'aarch64-apple-darwin',
  'macos-x86_64': 'x86_64-apple-darwin',
};

export function metadata() {
  const data = JSON.parse(execFileSync('cargo', [
    'metadata', '--locked', '--no-deps', '--format-version', '1',
  ], { cwd: root }));
  const pkg = data.packages.find(p => p.name === 'cyder-can-utils');
  return { version: pkg.version, crate: dirname(pkg.manifest_path), target: data.target_directory };
}

export function assets(version, platform) {
  if (!Object.hasOwn(targets, platform)) throw Error('Unsupported platform');
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version) ||
      version.split('.').some((n, i) => Number(n) > [255, 255, 65535][i])) {
    throw Error('Expected a stable major.minor.patch version within MSI version limits');
  }
  const base = `cyder-can-utils-${version}-${platform}`;
  const windows = platform.startsWith('windows-');
  return [base + (windows ? '.msi' : '.pkg'), base + (windows ? '.zip' : '.tar.gz')];
}

// JacaPlan's detached signature format binds both the filename and payload.
function message(name, digest) {
  return Buffer.from(`${name}\n${digest.toString('base64')}\n`);
}

export function assemble(dir, version, signing) {
  const names = Object.keys(targets).flatMap(p => assets(version, p)).sort();
  if (JSON.stringify(readdirSync(dir).sort()) !== JSON.stringify(names)) {
    throw Error('Expected exactly six desktop assets for version ' + version);
  }
  const digests = names.map(name => {
    const path = join(dir, name);
    const stat = lstatSync(path);
    if (!stat.isFile() || !stat.size || stat.size > 512 * 1024 ** 2) {
      throw Error('Invalid release file ' + name);
    }
    return createHash('sha256').update(readFileSync(path)).digest();
  });
  if (signing) {
    const key = createPrivateKey(signing.privateKey);
    const pub = createPublicKey(key).export({ format: 'jwk' });
    if (pub.crv !== 'Ed25519' || Buffer.from(pub.x, 'base64url').toString('base64') !== signing.publicKey) {
      throw Error('The Ed25519 signing key does not match CYDER_RELEASE_PUBLIC_KEY');
    }
    names.forEach((name, i) => {
      const payload = message(name, digests[i]);
      const signature = sign(null, payload, key);
      if (!verify(null, payload, createPublicKey(key), signature)) throw Error('Signature check failed');
      writeFileSync(join(dir, name + '.sig'), signature, { flag: 'wx' });
    });
  }
  const sums = names.map((n, i) => `${digests[i].toString('hex')}  ${n}\n`).join('');
  writeFileSync(join(dir, 'SHA256SUMS'), sums, { flag: 'wx' });
  return sums;
}

if (resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [, , dir, mode] = process.argv;
  if (!dir || !['checksums', 'sign'].includes(mode)) {
    throw Error('Usage: node scripts/desktop-release.mjs <asset-directory> checksums|sign');
  }
  const signing = mode === 'sign' ? {
    privateKey: process.env.CYDER_RELEASE_SIGNING_KEY,
    publicKey: process.env.CYDER_RELEASE_PUBLIC_KEY,
  } : null;
  delete process.env.CYDER_RELEASE_SIGNING_KEY;
  const { version } = metadata();
  console.log(assemble(dir, version, signing));
  if (process.env.GITHUB_OUTPUT) {
    writeFileSync(process.env.GITHUB_OUTPUT, `version=${version}\n`, { flag: 'a' });
  }
}
