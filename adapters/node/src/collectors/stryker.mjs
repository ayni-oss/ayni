import { readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

// This script lives in scratch. Resolve Stryker from the checked-out package.
const project = createRequire(join(process.cwd(), "package.json"));
const { Stryker } = await import(pathToFileURL(project.resolve("@stryker-mutator/core")));
const configured = readdirSync(".").some(name => /^\.?stryker\.conf(?:ig)?\.(?:json|[mc]?js)$/.test(name));

// Stryker's JSON destination is a configuration option with no CLI switch.
await new Stryker({
  testRunner: "vitest",
  reporters: ["json"],
  jsonReporter: { fileName: join(process.env.AYNI_WORK_DIR, "mutation.json") },
  tempDirName: join(process.env.TMPDIR, "sandbox"),
  cleanTempDir: "always",
  fileLogLevel: "off",
  inPlace: false,
  incremental: false,
  // Keep explicit project concurrency and exclusions. On unconfigured
  // targets, avoid spawning a Vitest process per core or copying old results.
  ...(configured ? {} : { concurrency: 1, ignorePatterns: [".ayni", ".stryker-tmp", "coverage"] }),
}).runMutationTest();
