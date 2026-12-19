/** Entry point of the page. The package is loaded exactly as installed. */
import * as api from "gagarchive-browser";
import { browserCases, remoteCases } from "../suite/fetch.ts";
import { cases } from "../suite/format.ts";

const all = { ...cases, ...remoteCases, ...browserCases };

async function run(title: string, origin: string): Promise<void> {
  const load = async (name: string) => {
    const response = await fetch(`/vectors/${name}`);
    if (!response.ok) throw new Error(`cannot load ${name}`);
    return new Uint8Array(await response.arrayBuffer());
  };
  const manifest = await (await fetch("/vectors/manifest.json")).json();
  await all[title]!({ api, load, manifest, origin });
}

Object.assign(globalThis, { run, titles: Object.keys(all), api });
