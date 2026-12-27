// Bundles the plugins of this folder into the plugins folder of Equicord, which loaders built with the dev feature read.
// Usage: node userplugins/build.ts [folder]
import { existsSync } from "fs";
import { mkdir, readdir, writeFile } from "fs/promises";
import { createRequire } from "module";
import { homedir } from "os";
import { join } from "path";
import { runInNewContext } from "vm";

const root = import.meta.dirname;
const { build } = createRequire(join(root, "../plugins/package.json"))("esbuild");

function equicordFolder(): string {
    if (process.env.EQUICORD_HOME) return process.env.EQUICORD_HOME;
    if (process.env.LOCALAPPDATA) return join(process.env.LOCALAPPDATA, "Equicord");
    return join(process.env.XDG_DATA_HOME || join(homedir(), ".local/share"), "equicord");
}

// Runs the bundle once against a stub equicord to read what it passes to definePlugin.
function manifest(code: string): Record<string, any> {
    let found: Record<string, any> | undefined;
    const anything: any = new Proxy(() => anything, { get: (_, key) => typeof key === "symbol" ? undefined : anything });
    const stub: Record<string, any> = {
        definePlugin: (plugin: Record<string, any>) => found = plugin,
        definePluginSettings: (def: object) => ({ def, store: {} }),
    };
    runInNewContext(code, { equicord: new Proxy(stub, { get: (target, key: string) => target[key] ?? anything }) });
    if (!found) throw new Error("definePlugin was never called");
    return found;
}

const out = process.argv[2] ?? join(equicordFolder(), "plugins");
const names = (await readdir(root)).filter(name => existsSync(join(root, name, "index.ts")));
await mkdir(out, { recursive: true });
for (const name of names) {
    const { outputFiles } = await build({
        entryPoints: [join(root, name, "index.ts")],
        tsconfig: join(root, "tsconfig.json"),
        bundle: true,
        write: false,
        format: "iife",
        target: "es2023",
        charset: "utf8",
        logLevel: "warning",
    });
    const code: string = outputFiles[0].text;
    const plugin = manifest(code);
    const header = [
        `// @name ${plugin.name}`,
        `// @description ${plugin.description}`,
        ...plugin.authors.map((author: Record<string, any>) => `// @author ${author.name} ${author.id}`),
        `// @tags ${plugin.tags.join(", ")}`,
        ...(plugin.patches ?? []).map((patch: object) => `// @patch ${JSON.stringify(patch)}`),
    ];
    const file = join(out, `${name}.js`);
    await writeFile(file, `${header.join("\n")}\n${code}`);
    console.log(`Wrote ${file}`);
}
