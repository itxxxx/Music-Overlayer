// Builds resources/media-bridge.exe from media-bridge.cs and media-native.cs, with the C# compiler
// that comes with Windows (.NET Framework 4.x). Skipped, with a note, where there's no compiler:
// the app then falls back to media-bridge.ps1.
import { execFileSync } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..')
const resources = path.join(root, 'resources')
const sources = ['media-bridge.cs', 'media-native.cs'].map((name) => path.join(resources, name))
const manifest = path.join(resources, 'media-bridge.manifest')
const output = path.join(resources, 'media-bridge.exe')
const framework = path.join(process.env.SystemRoot ?? 'C:\\Windows', 'Microsoft.NET', 'Framework64', 'v4.0.30319')
const csc = path.join(framework, 'csc.exe')

if (process.platform !== 'win32' || !existsSync(csc)) {
  console.warn('media-bridge.exe not built: no .NET Framework C# compiler here; the app will use media-bridge.ps1.')
  process.exit(0)
}
const newest = Math.max(...[...sources, manifest].map((file) => statSync(file).mtimeMs), statSync(fileURLToPath(import.meta.url)).mtimeMs)
if (existsSync(output) && statSync(output).mtimeMs >= newest && !process.argv.includes('--force')) {
  console.log('media-bridge.exe is up to date.')
  process.exit(0)
}
execFileSync(
  csc,
  [
    '-nologo',
    '-optimize+',
    '-platform:anycpu',
    // No console of its own (and so no conhost.exe next to it): its input and output are the pipes
    // the app gives it. Run by hand, pipe its output to see it (media-bridge.exe -Diagnose | more).
    '-target:winexe',
    `-out:${output}`,
    `-win32manifest:${manifest}`,
    `-r:${path.join(framework, 'System.Web.Extensions.dll')}`,
    ...sources
  ],
  { stdio: 'inherit' }
)
console.log(`Built ${path.relative(root, output)}`)
