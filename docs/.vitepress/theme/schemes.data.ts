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
    `${crates}/prtui-tui/schemes.tsv`,
    `${crates}/prtui-tui/src/renderer/*.rs`,
    `${crates}/prtui/src/themes.rs`,
  ],
  load(files) {
    const table = files.find((file) => file.endsWith("schemes.tsv"))!;
    const output = execFileSync(
      "cargo",
      ["run", "--quiet", "-p", "prtui", "--", "themes", "--json"],
      {
        cwd: dirname(table),
        encoding: "utf8",
      },
    );

    // Each line is the slug, the colors, the name, and the author.
    const credits = new Map(
      readFileSync(table, "utf8")
        .split("\n")
        .filter((line) => line && !line.startsWith("#"))
        .map((line) => {
          const [slug, , name, author] = line.split("\t");
          return [slug, { name, author }];
        }),
    );

    return JSON.parse(output).map((theme: Omit<Scheme, "name" | "author">) => {
      const credit = credits.get(theme.slug);
      return {
        ...theme,
        name: credit?.name || theme.slug,
        author: (credit?.author ?? "").replace(/\s*[(<][^)>]*[)>]/g, ""),
      };
    });
  },
});
