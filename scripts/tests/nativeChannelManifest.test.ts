// The v2 channel manifest a native Windows release publishes (scripts/native-channel-manifest.mjs). The fixture it
// must reproduce byte for byte is the one the updater crate parses in its own tests
// (crates/beebeeb-updater/src/manifest.rs), so the script and the crate cannot drift apart unnoticed.
import { describe, expect, test } from 'bun:test'
import { createHash, generateKeyPairSync, sign } from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'

import { buildDarwinManifest, buildManifest, parseVersion, shortNotes, signedFileName, verifyMinisign } from '../native-channel-manifest.mjs'

const FIXTURE = path.join(import.meta.dir, '..', '..', 'crates', 'beebeeb-updater', 'tests', 'fixtures', 'native-manifest-shape.json')
const NAME = 'Beebeeb_0.9.0_x64-setup.exe'
const b64 = (value: Buffer | string) => Buffer.from(value).toString('base64')

/** A minisign key pair made for this run (none is committed), signing in the form Tauri's signer writes. */
function testKey() {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519')
  const raw = publicKey.export({ format: 'der', type: 'spki' }).subarray(12)
  const keyId = Buffer.from('0102030405060708', 'hex')
  const pubkey = b64(`untrusted comment: minisign public key\n${b64(Buffer.concat([Buffer.from('Ed'), keyId, raw]))}\n`)
  const sigFor = (bytes: Buffer, file: string) => {
    const signature = sign(null, createHash('blake2b512').update(bytes).digest(), privateKey)
    const comment = `timestamp:1800000000\tfile:${file}`
    const global = sign(null, Buffer.concat([signature, Buffer.from(comment)]), privateKey)
    const line = b64(Buffer.concat([Buffer.from('ED'), keyId, signature]))
    return b64(`untrusted comment: signature from tauri secret key\n${line}\ntrusted comment: ${comment}\n${b64(global)}\n`)
  }
  return { pubkey, sigFor }
}

/** A release page whose app-notes block for `version` is `lines`. */
const page = (version: string, lines: string) => `# Beebeeb Desktop ${version}\n\nThe long story.\n\n<!-- app-notes ${version}\n${lines}\n-->\n\n<!-- changelog\ntitle: x\n-->\n`

const key = testKey()
const INSTALLER = Buffer.alloc(9_000_001, 7)
const honest = {
  version: '0.9.0',
  channel: 'beta',
  installerName: NAME,
  installerBytes: INSTALLER,
  signature: key.sigFor(INSTALLER, NAME),
  pubkey: key.pubkey,
  notes: page('0.9.0', '# Beebeeb Desktop 0.9.0 - native'),
  date: '2026-11-20T10:00:00Z',
}

describe('native channel manifest', () => {
  test('writes the shape the updater crate reads', () => {
    // The signature differs per run (a fresh key); everything else, key order included, is the fixture's bytes.
    const fixture = fs.readFileSync(FIXTURE, 'utf8')
    const manifest = buildManifest(honest)
    for (const platform of Object.values(manifest.platforms)) platform.signature = JSON.parse(fixture).platforms['windows-x86_64'].signature
    expect(`${JSON.stringify(manifest, null, 2)}\n`).toBe(fixture)
  })

  test('points both Windows targets at our own host and names product, channel and size', () => {
    const manifest = buildManifest(honest)
    expect(Object.keys(manifest.platforms).sort()).toEqual(['windows-x86_64', 'windows-x86_64-nsis'])
    for (const platform of Object.values(manifest.platforms)) {
      expect(platform.url).toBe(`https://releases.beebeeb.io/desktop/artifacts/0.9.0/${NAME}`)
      expect(platform.size).toBe(9_000_001)
    }
    expect([manifest.product, manifest.channel, manifest.version]).toEqual(['desktop', 'beta', '0.9.0'])
  })

  test('refuses each bad input by name', () => {
    const refusal = (change: Partial<typeof honest>) => {
      try {
        buildManifest({ ...honest, ...change })
      } catch (error) {
        return (error as Error).message
      }
      return 'accepted'
    }
    expect(refusal({})).toBe('accepted')
    expect(refusal({ version: '0.9.0-beta.1' })).toContain('plain semver')
    expect(refusal({ version: '0.8.25', installerName: 'Beebeeb_0.8.25_x64-setup.exe', notes: '0.8.25' })).toContain('older than the first native release')
    expect(refusal({ channel: 'nightly' })).toContain('alpha, beta or stable')
    expect(refusal({ installerName: 'Beebeeb Test_0.9.0_x64-setup.exe' })).toContain('must be named')
    expect(refusal({ installerBytes: Buffer.alloc(0) })).toContain('empty')
    expect(refusal({ signature: key.sigFor(INSTALLER, 'Beebeeb_0.8.22_x64-setup.exe') })).toContain("signs 'Beebeeb_0.8.22_x64-setup.exe'")
    // A truncated download of the release asset, one changed byte, and another key's signature of the right file.
    expect(refusal({ installerBytes: INSTALLER.subarray(0, 9_000_000) })).toContain('not the file its signature signs')
    const changed = Buffer.from(INSTALLER)
    changed[4_000_000] ^= 1
    expect(refusal({ installerBytes: changed })).toContain('not the file its signature signs')
    expect(refusal({ signature: testKey().sigFor(INSTALLER, NAME) })).toContain('not the file its signature signs')
    expect(refusal({ signature: 'PGh0bWw+' })).toContain("signs 'null'")
    expect(refusal({ date: 'yesterday' })).toContain('must look like')
    expect(refusal({ notes: '# Beebeeb Desktop 0.8.9' })).toContain('do not name 0.9.0')
    expect(refusal({ notes: '# Beebeeb Desktop 0.9.0' })).toContain("no '<!-- app-notes 0.9.0' block")
  })

  test('the manifest carries the marked block of the release page, not the page', () => {
    expect(shortNotes(page('0.9.4', '- one\n- two'), '0.9.4')).toBe('- one\n- two\n')
    // The body as GitHub hands it back, and the same text for both systems.
    expect(shortNotes(page('0.9.4', '- one\n- two').replaceAll('\n', '\r\n'), '0.9.4', { existingRelease: true })).toBe('- one\n- two\n')
    const refused = (text: string, version = '0.9.4', existingRelease = false) => () => shortNotes(text, version, { existingRelease })
    expect(refused('# 0.9.4', '0.9.4', true)).toThrow('no')
    expect(refused(page('0.9.3', '- one'))).toThrow('written for 0.9.3')
    expect(refused(page('0.9.10', '- one'), '0.9.1')).toThrow('written for 0.9.10')
    expect(shortNotes(page('0.9.10', '- one'), '0.9.10')).toBe('- one\n')
    expect(refused(page('0.9.4', ''))).toThrow('empty')
    expect(refused(page('0.9.4', Array(13).fill('- x').join('\n')))).toThrow('13 lines')
    expect(shortNotes(page('0.9.4', Array(12).fill('- x').join('\n')), '0.9.4').split('\n').length).toBe(13)
    expect(refused(page('0.9.4', 'x'.repeat(1201)))).toThrow('1201 characters')
    expect(refused(page('0.9.4', 'x'.repeat(1200)))).not.toThrow()
    expect(refused('<!-- app-notes 0.9.4\n- one\n\n<!-- changelog\ntitle: x\n-->\n')).toThrow('another comment mark')
    expect(refused('<!-- app-notes 0.9.4\n- one\n')).toThrow('close with')
    expect(refused(page('0.9.4', '- one') + page('0.9.4', '- two'))).toThrow('more than one')
  })

  test('only an existing release from before the block takes the fixed text', () => {
    const old = '# Beebeeb Desktop 0.9.3'
    expect(shortNotes(old, '0.9.3', { existingRelease: true })).toBe('Beebeeb 0.9.3. The release page on GitHub lists what changed in this version.\n')
    expect(() => shortNotes(old, '0.9.3')).toThrow('no')
    expect(() => shortNotes('# 0.9.4', '0.9.4', { existingRelease: true })).toThrow('no')
    // A withdrawal on Windows (publish_existing) and the Mac publish after it give the same text.
    const bare = { ...honest, notes: '# Beebeeb Desktop 0.9.0' }
    const windows = buildManifest({ ...bare, allowLower: true })
    const macName = 'Beebeeb_0.9.0_universal.app.tar.gz'
    const mac = buildDarwinManifest({ ...bare, installerName: macName, signature: key.sigFor(INSTALLER, macName), existing: windows })
    expect(mac.notes).toBe(windows.notes)
    expect(() => buildManifest(bare)).toThrow('app-notes')
  })

  test('a Mac publish writes one entry for both kinds of Mac (url, signature, size) and the two platforms merge both ways', () => {
    const MAC_NAME = 'Beebeeb_0.9.0_universal.app.tar.gz'
    const MAC = Buffer.alloc(12_345_678, 3)
    const mac = { ...honest, installerName: MAC_NAME, installerBytes: MAC, signature: key.sigFor(MAC, MAC_NAME) }
    const macOnly = buildDarwinManifest(mac)
    expect(Object.keys(macOnly.platforms)).toEqual(['darwin-aarch64', 'darwin-x86_64'])
    expect(macOnly.platforms['darwin-aarch64']).toEqual({
      url: `https://releases.beebeeb.io/desktop/artifacts/0.9.0/${MAC_NAME}`,
      signature: mac.signature.trim(),
      size: 12_345_678,
    })
    expect(macOnly.platforms['darwin-x86_64']).toEqual(macOnly.platforms['darwin-aarch64'])
    const windowsOnly = buildManifest(honest)

    // Windows first, then the Mac publish on top of it; and the reverse. Same entries either way.
    const macOverWindows = buildDarwinManifest({ ...mac, existing: windowsOnly })
    const windowsOverMac = buildManifest({ ...honest, existing: macOnly })
    for (const merged of [macOverWindows, windowsOverMac]) {
      expect(Object.keys(merged.platforms).sort()).toEqual(['darwin-aarch64', 'darwin-x86_64', 'windows-x86_64', 'windows-x86_64-nsis'])
      expect(merged.platforms['darwin-aarch64']).toEqual(macOnly.platforms['darwin-aarch64'])
      expect(merged.platforms['windows-x86_64-nsis']).toEqual(windowsOnly.platforms['windows-x86_64-nsis'])
    }
    // A re-publish of one platform replaces its own entry and keeps the other's.
    expect(buildManifest({ ...honest, existing: macOverWindows }).platforms['darwin-aarch64']).toEqual(macOnly.platforms['darwin-aarch64'])
    // A Mac re-publish of the same version replaces the old Mac entry and keeps the Windows ones.
    const OLD_MAC = Buffer.alloc(1_000, 5)
    const staleMac = buildDarwinManifest({ ...mac, installerBytes: OLD_MAC, signature: key.sigFor(OLD_MAC, MAC_NAME), existing: windowsOnly })
    const republished = buildDarwinManifest({ ...mac, existing: staleMac })
    expect(Object.keys(republished.platforms).sort()).toEqual(['darwin-aarch64', 'darwin-x86_64', 'windows-x86_64', 'windows-x86_64-nsis'])
    expect(republished.platforms['darwin-aarch64']).toEqual(macOnly.platforms['darwin-aarch64'])
    expect(republished.platforms['windows-x86_64']).toEqual(windowsOnly.platforms['windows-x86_64'])
    expect(republished.platforms['windows-x86_64-nsis']).toEqual(windowsOnly.platforms['windows-x86_64-nsis'])
    // Another channel's manifest is never merged; the channel never rolls back, and a Mac publish never strands Windows.
    expect(() => buildDarwinManifest({ ...mac, existing: { ...windowsOnly, channel: 'stable' } })).toThrow('desktop/beta')
    expect(() => buildDarwinManifest({ ...mac, existing: { ...windowsOnly, version: '0.9.1' } })).toThrow('refusing to publish the lower 0.9.0')
    expect(() => buildManifest({ ...honest, existing: { ...macOnly, version: '0.9.1' } })).toThrow('refusing to publish the lower 0.9.0')
    expect(() => buildDarwinManifest({ ...mac, existing: { ...windowsOnly, version: '0.8.30' } })).toThrow('publish the Windows build of 0.9.0 first')
    // The Mac artefact has its own name and signature rules.
    expect(() => buildDarwinManifest({ ...mac, installerName: NAME })).toThrow('must be named Beebeeb_0.9.0_universal.app.tar.gz')
    expect(() => buildDarwinManifest({ ...mac, signature: key.sigFor(MAC, NAME) })).toThrow('the signature signs')
  })

  test('reads versions and signed file names strictly', () => {
    expect(parseVersion('0.10.2')).toEqual([0, 10, 2])
    expect(parseVersion('01.0.0')).toBeNull()
    expect(signedFileName(key.sigFor(INSTALLER, 'a.exe'))).toBe('a.exe')
    expect(signedFileName('')).toBeNull()
    expect(verifyMinisign(INSTALLER, honest.signature, key.pubkey)).toBe(true)
    expect(verifyMinisign(INSTALLER, honest.signature, 'AAAA')).toBe(false)
  })
})

// The native line has its own key (crates/beebeeb-updater/keys/updater-v2.pub). The pipeline reads that one file:
// the command line takes it as --pubkey, and the key guard as --pubkey-file.
describe('the native line is signed by the v2 key only', () => {
  const V2_PUB = path.join(import.meta.dir, '..', '..', 'crates', 'beebeeb-updater', 'keys', 'updater-v2.pub')
  const script = (name: string) => path.join(import.meta.dir, '..', name)
  const run = (args: string[]) => Bun.spawnSync(['node', ...args], { stdout: 'pipe', stderr: 'pipe' })
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'native-manifest-'))
  const write = (name: string, content: Buffer | string) => {
    const file = path.join(tmp, name)
    fs.writeFileSync(file, content)
    return file
  }

  test('the committed v2 key is a minisign public key and not the 0.8.x one', () => {
    const v2 = fs.readFileSync(V2_PUB, 'utf8').trim()
    const old = fs.readFileSync(path.join(import.meta.dir, '..', '..', 'crates', 'beebeeb-updater', 'keys', 'updater-0.8.pub'), 'utf8').trim()
    expect(v2).not.toBe(old)
    expect(Buffer.from(v2, 'base64').toString('utf8')).toStartWith('untrusted comment: minisign public key: FED25848C41F2348\n')
    // Pinned in a second place (and a third: release-native-windows.yml): replacing the committed key alone fails.
    expect(createHash('sha256').update(fs.readFileSync(V2_PUB)).digest('hex')).toBe('8e8ab5cb63a9e1e467135a79dabb9dd9f58895f547a078fd7d61a24244ad3284')
  })

  test('--verify accepts the right key, bytes and name, and refuses each single lie', () => {
    const manifest = Buffer.from('{"version":"0.9.0"}\n')
    const file = write('stable.json', manifest)
    const pub = write('test.pub', key.pubkey)
    const sig = write('stable.json.sig', key.sigFor(manifest, 'stable.json'))
    const verify = (overrides: Record<string, string>) => {
      const args = { verify: file, sig, 'signed-name': 'stable.json', pubkey: pub, ...overrides }
      return run([script('native-channel-manifest.mjs'), ...Object.entries(args).flatMap(([k, v]) => [`--${k}`, v])]).exitCode
    }
    expect(verify({})).toBe(0)
    expect(verify({ 'signed-name': 'beta.json' })).toBe(1)
    expect(verify({ verify: write('other.json', '{"version":"0.9.1"}\n') })).toBe(1)
    expect(verify({ pubkey: write('other.pub', testKey().pubkey) })).toBe(1)
    // A manifest signed by a test key is not signed by the committed v2 key.
    expect(verify({ pubkey: V2_PUB })).toBe(1)
  })

  // The Windows workflow passes both flags on every publish: the Mac entry stays, and only a withdrawal goes lower.
  test('--existing and --allow-lower together', () => {
    const out = path.join(tmp, 'out.json')
    const publish = (existing: object, allowLower: 'true' | 'false') => {
      fs.rmSync(out, { force: true })
      const args = {
        version: '0.9.0', channel: 'beta', 'allow-lower': allowLower,
        installer: write(NAME, INSTALLER), sig: write(`${NAME}.sig`, honest.signature), notes: write('notes.md', page('0.9.0', '- notes')),
        pubkey: write('both.pub', key.pubkey), existing: write('existing.json', JSON.stringify(existing)), out,
      }
      return run([script('native-channel-manifest.mjs'), ...Object.entries(args).flatMap(([k, v]) => [`--${k}`, v])]).exitCode
    }
    const written = () => JSON.parse(fs.readFileSync(out, 'utf8'))
    const mac = { url: 'm', signature: 's', size: 1 }
    const same = { product: 'desktop', channel: 'beta', version: '0.9.0', platforms: { 'darwin-aarch64': mac } }
    for (const allow of ['true', 'false'] as const) {
      expect(publish(same, allow)).toBe(0)
      expect(written().platforms['darwin-aarch64']).toEqual(mac)
      expect(Object.keys(written().platforms).length).toBe(3)
    }
    const higher = { ...same, version: '0.9.1' }
    expect(publish(higher, 'false')).toBe(1)
    expect(fs.existsSync(out)).toBe(false)
    expect(publish(higher, 'true')).toBe(0)
    expect(written().version).toBe('0.9.0')
    // An entry of another version names another file: not carried over.
    expect(Object.keys(written().platforms).sort()).toEqual(['windows-x86_64', 'windows-x86_64-nsis'])
  })

  test('the key guard, pointed at the v2 key, refuses a signature the 0.8.x key made', () => {
    const published = JSON.parse(fs.readFileSync(path.join(import.meta.dir, '..', '..', 'crates', 'beebeeb-updater', 'tests', 'fixtures', 'desktop-latest-0.8.22.json'), 'utf8'))
    const oldSig = write('old.sig', published.platforms['windows-x86_64-nsis'].signature)
    const guard = script('check-updater-signature-key.mjs')
    expect(run([guard, '--sig', oldSig]).exitCode).toBe(0) // the control: it IS the 0.8.x key's
    const refused = run([guard, '--pubkey-file', V2_PUB, '--sig', oldSig])
    expect(refused.exitCode).toBe(1)
    expect(refused.stdout.toString()).toContain('the expected key is FED25848C41F2348')
  })
})
