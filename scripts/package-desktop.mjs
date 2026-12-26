import { execFileSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { assets, metadata, root, targets } from './desktop-release.mjs';

const run = (file, args, opts = {}) => execFileSync(file, args, { cwd: root, stdio: 'inherit', ...opts });
const output = (file, args) => execFileSync(file, args, { cwd: root, encoding: 'utf8' }).trim();
const host = output('rustc', ['-vV']).match(/^host: (\S+)$/m)[1];
const platform = process.argv[2] ?? Object.keys(targets).find(p => targets[p] === host);
const { crate, target, version } = metadata();
const [installer, portable] = assets(version, platform);
const windows = platform.startsWith('windows-');
if (process.platform !== (windows ? 'win32' : 'darwin')) {
  throw Error('Build on a native Windows or macOS host');
}
const arch = platform === 'macos-aarch64' ? 'arm64' : 'x86_64';
const triple = targets[platform];
const dist = join(target, 'desktop', platform);
const tools = ['canserver', 'candump', 'cansend'];
const docs = {
  'QuickStart.txt': 'packaging/QuickStart.txt',
  'LICENSE-MIT': 'LICENSE-MIT',
  'LICENSE-APACHE': 'LICENSE-APACHE',
  'LICENSE-libusb.txt': 'vendor/libusb1-sys/libusb/COPYING',
};

function checkTools(dir) {
  for (const tool of tools) {
    const exe = join(dir, tool + (windows ? '.exe' : ''));
    if (!windows) run('lipo', [exe, '-verify_arch', arch]);
    if (output(exe, ['--version']) !== `${tool} ${version}`) throw Error('Wrong version in ' + exe);
  }
}

function buildMac(work, bundle) {
  const prefix = join(work, 'tools');
  const bin = join(prefix, 'bin');
  const paths = join(work, 'paths');
  mkdirSync(bin, { recursive: true });
  mkdirSync(paths, { recursive: true });
  for (const tool of tools) copyFileSync(join(bundle, tool), join(bin, tool));
  for (const file of Object.keys(docs)) copyFileSync(join(bundle, file), join(prefix, file));
  writeFileSync(join(paths, 'cyder-can-utils'), '/Library/CyderCANUtils/bin\n');

  const resources = join(root, 'packaging', 'macos');
  const distribution = join(work, 'Distribution.xml');
  writeFileSync(distribution, readFileSync(join(resources, 'Distribution.xml'), 'utf8')
    .replaceAll('@VERSION@', version).replaceAll('@ARCH@', arch));
  // Separate roots keep /Library and /private/etc out of the installer receipts.
  const id = 'com.cyborgdynamics.cyder-can-utils';
  for (const [source, destination, identifier, pkg] of [
    [prefix, '/Library/CyderCANUtils', id, 'tools.pkg'],
    [paths, '/private/etc/paths.d', id + '.path', 'path.pkg'],
  ]) {
    run('pkgbuild', ['--root', source, '--install-location', destination, '--ownership', 'recommended',
      '--identifier', identifier, '--version', version, join(work, pkg)]);
  }
  run('productbuild', ['--distribution', distribution, '--resources', resources,
    '--package-path', work, join(work, installer)]);
  const expanded = join(work, 'expanded');
  run('pkgutil', ['--expand-full', join(work, installer), expanded]);
  checkTools(join(expanded, 'tools.pkg', 'Payload', 'bin'));
  if (readFileSync(join(expanded, 'path.pkg', 'Payload', 'cyder-can-utils'), 'utf8')
      !== '/Library/CyderCANUtils/bin\n') throw Error('Missing macOS login path');
}

function buildWindows(work, bundle) {
  const wix = name => process.env.WIX ? join(process.env.WIX, 'bin', name) : name;
  const obj = join(work, 'main.wixobj');
  run(wix('candle.exe'), ['-nologo', '-arch', 'x64', '-dVersion=' + version,
    '-dCargoTargetBinDir=' + bundle, '-dSourceRoot=' + root, '-dCrateRoot=' + crate,
    '-out', obj, join(crate, 'wix', 'main.wxs')]);
  run(wix('light.exe'), ['-nologo', '-ext', 'WixUIExtension', '-out', join(work, installer), obj]);
}

run('cargo', ['build', '--release', '--locked', '--package', 'cyder-can-utils', '--bins',
  ...(triple === host ? [] : ['--target', triple])]);
const release = join(target, triple === host ? '' : triple, 'release');
const work = mkdtempSync(join(tmpdir(), 'cyder-pack-'));
try {
  const name = 'cyder-can-utils-' + version + '-' + platform;
  const bundle = join(work, name);
  mkdirSync(bundle);
  for (const tool of tools) {
    const exe = tool + (windows ? '.exe' : '');
    copyFileSync(join(release, exe), join(bundle, exe));
    if (!windows) chmodSync(join(bundle, exe), 0o755);
  }
  for (const [file, source] of Object.entries(docs)) copyFileSync(join(root, source), join(bundle, file));
  checkTools(bundle);

  // Use native bsdtar on both hosts. Windows Git Bash also ships a GNU tar.
  const tar = windows ? join(process.env.SystemRoot, 'System32', 'tar.exe') : '/usr/bin/tar';
  run(tar, [windows ? '-acf' : '-czf', join(work, portable), '-C', work, name],
    { env: { ...process.env, COPYFILE_DISABLE: '1' } });
  const extracted = join(work, 'extracted');
  mkdirSync(extracted);
  run(tar, ['-xf', join(work, portable), '-C', extracted]);
  checkTools(join(extracted, name));
  if (windows) buildWindows(work, bundle);
  else buildMac(work, bundle);

  mkdirSync(dist, { recursive: true });
  for (const file of [installer, portable]) {
    copyFileSync(join(work, file), join(dist, file));
    console.log(join(dist, file));
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
