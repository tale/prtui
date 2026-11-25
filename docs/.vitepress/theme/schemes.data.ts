import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import { defineLoader } from "vitepress";

export interface Scheme {
  slug: string;
  name: string;
  author: string;
  mode: "dark" | "light";
  colors: Record<string, string>;
}

declare const data: Scheme[];
export { data };

const crates = "../../../crates";

export default defineLoader({
  watch: [
    `${crates}/prtui-tui/schemes.conf`,
    `${crates}/prtui-tui/src/renderer/*.rs`,
    `${crates}/prtui/src/themes.rs`,
  ],
  load(files) {
    const conf = files.find((file) => file.endsWith("schemes.conf"))!;
    const output = execFileSync(
      "cargo",
      ["run", "--quiet", "-p", "prtui", "--", "themes", "--json"],
      {
        cwd: dirname(conf),
        encoding: "utf8",
      },
    );

    const bodies = new Map(
      readFileSync(conf, "utf8")
        .split("\n[")
        .slice(1)
        .map((section) => section.split(/\]\n(.*)/s) as [string, string]),
    );

    return JSON.parse(output).map((theme: Omit<Scheme, "name" | "author">) => {
      const body = bodies.get(theme.slug) ?? "";
      return {
        ...theme,
        name: field(body, "name") || theme.slug,
        author: field(body, "author").replace(/\s*[(<][^)>]*[)>]/g, ""),
      };
    });
  },
});

function field(body: string, key: string) {
  return body.match(new RegExp(`^${key}:\\s*"?([^"\\n]*)`, "m"))?.[1].trim() ?? "";
}
