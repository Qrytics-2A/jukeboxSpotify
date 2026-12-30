import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';

const cli = createRequire(import.meta.url).resolve('@tauri-apps/cli/tauri.js');
const result = spawnSync(process.execPath, [cli, 'dev', ...process.argv.slice(2)], {
	stdio: 'inherit', env: { ...process.env, JUKEBOX_MOCK: '1' }
});
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
