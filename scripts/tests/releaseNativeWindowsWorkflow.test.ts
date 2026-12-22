import { describe, expect, test } from 'bun:test'
import fs from 'node:fs'
import path from 'node:path'

const file = path.join(import.meta.dir, '..', '..', '.github', 'workflows', 'release-native-windows.yml')
const text = fs.readFileSync(file, 'utf8')
const wf = (Bun as any).YAML.parse(text)

type Step = { name?: string; run?: string; uses?: string; env?: Record<string, string>; with?: Record<string, string> }
const steps = (job: string) => wf.jobs[job].steps as Step[]
const step = (job: string, name: string) => {
  const found = steps(job).filter((s) => s.name === name)
  expect(found.length).toBe(1)
  return found[0]
}
const inputs = (wf.on ?? wf['true']).workflow_dispatch.inputs // YAML 1.1 reads the key "on" as true

describe('release-native-windows workflow', () => {
  test('the channel a build starts on is its own input, stable unless someone says otherwise', () => {
    expect(inputs.starts_on.default).toBe('stable')
    expect(inputs.starts_on.options).toEqual(['stable', 'beta', 'alpha'])
    const env = step('build', 'Build the native app').env!
    expect(env.BEEBEEB_RELEASE_CHANNEL).toBe('${{ inputs.starts_on }}')
  })

  test('a stable release that starts on alpha or beta is refused', () => {
    const script = step('validate-release-inputs', 'Validate version and channel').run!
    const run = (channel: string, startsOn: string) =>
      Bun.spawnSync(['bash', '-c', script], { env: { PATH: process.env.PATH!, RELEASE_VERSION: '0.9.4', RELEASE_CHANNEL: channel, STARTS_ON: startsOn } }).exitCode
    for (const channel of ['alpha', 'beta', 'stable']) expect(run(channel, 'stable')).toBe(0)
    expect(run('alpha', 'alpha')).toBe(0)
    expect(run('stable', 'alpha')).toBe(1)
    expect(run('stable', 'beta')).toBe(1)
    expect(run('alpha', 'nightly')).toBe(1)
  })

  test('the Visual C++ runtime goes inside every exe of the build job', () => {
    expect(wf.jobs.build.env.CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS).toBe('-C target-feature=+crt-static')
    // RUSTFLAGS, or the encoded form, would replace it without a word.
    expect(text).not.toMatch(/^\s+(CARGO_ENCODED_)?RUSTFLAGS:/m)
  })

  test('a release is a Pre-release until it is on stable, and only then Latest', () => {
    const create = step('release', 'Create release').with!
    expect(create.prerelease).toBe("${{ inputs.channel != 'stable' }}")
    expect(create.make_latest).toBe('false')
    expect(wf.jobs['mark-latest'].if).toContain("inputs.channel == 'stable'")
    const mark = step('mark-latest', 'Mark desktop-v<version> as the latest release').run!
    expect(mark).toContain('-F prerelease=false -f make_latest=true')
  })

  test('one publish can both withdraw a build and keep the Mac entry', () => {
    const generate = step('publish-manifest', 'Generate the v2 channel manifest')
    expect(generate.env!.ALLOW_LOWER).toBe("${{ inputs.publish_existing && 'true' || 'false' }}")
    const call = generate.run!.slice(generate.run!.indexOf('node desktop-src/scripts/native-channel-manifest.mjs'))
    expect(call).toContain('--allow-lower "$ALLOW_LOWER"')
    expect(call).toContain('"${existing[@]}"')
    expect(generate.run).toContain('existing=(--existing "releases-repo/desktop/v2/$file")')
  })

  test('the installer script tests run before anything is signed', () => {
    const names = steps('build').map((s) => s.name)
    const tests = names.indexOf('Installer script self-tests')
    expect(tests).toBeGreaterThan(names.indexOf('Fetch pinned NSIS and the NSIS helper plugin'))
    expect(tests).toBeLessThan(names.indexOf('Azure login for Artifact Signing (OIDC)'))
  })
})
