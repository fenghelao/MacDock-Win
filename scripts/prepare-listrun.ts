import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const [, , executablePath, licensePath, extra] = process.argv;
if (!executablePath || !licensePath || extra) {
  throw new Error("Usage: npx tsx scripts/prepare-listrun.ts <listrun.exe> <LICENSE>");
}

const [executable, license] = await Promise.all([
  readFile(executablePath),
  readFile(licensePath, "utf8"),
]);

if (executable.length < 64 || executable.toString("ascii", 0, 2) !== "MZ") {
  throw new Error("ListRun must be a Windows executable");
}
const peOffset = executable.readUInt32LE(60);
if (peOffset > executable.length - 24 || executable.readUInt32LE(peOffset) !== 0x4550) {
  throw new Error("ListRun is missing a valid PE header");
}
if (!license.trim()) {
  throw new Error("ListRun's license file must not be empty");
}

const resourcesDir = resolve(import.meta.dirname, "../src/static/listrun");
await mkdir(resourcesDir, { recursive: true });
await writeFile(resolve(resourcesDir, "LICENSE.txt"), license);
await writeFile(resolve(resourcesDir, "listrun.exe"), executable);

const sha256 = createHash("sha256").update(executable).digest("hex");
console.log(`Staged ListRun into ${resourcesDir} (SHA-256 ${sha256})`);
