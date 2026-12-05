---
title: Themes
description: Color prtui with a bundled Base16 scheme, or pair one for light and dark terminals.
---

<script setup>
import SchemeGallery from './.vitepress/theme/SchemeGallery.vue'
</script>

# Themes

prtui colors code, diffs, and the interface from one Base16 scheme. The default
`auto` theme uses GitHub's light or dark colors to match the terminal background,
and switches when the background changes.

## Choose a theme

Run `prtui themes` to preview every scheme in your terminal. Press Enter to print
the `--theme` flag for the selected one.

Pass a scheme name to `--theme` to use it on any background:

```sh
prtui --theme catppuccin-mocha
```

To follow the terminal between light and dark, give one scheme for each:

```sh
prtui --theme light:catppuccin-latte,dark:catppuccin-mocha
```

To color code with the terminal's own palette, use `ansi`. The interface and
diff rows keep the `auto` colors:

```sh
prtui --theme ansi
```

Names ignore case. prtui adjusts code colors that sit too close to the background
or the diff rows, and the previews below show those adjusted colors.

## Bundled schemes

Select a name to copy its `--theme` flag. The schemes come from
[tinted-theming/schemes](https://github.com/tinted-theming/schemes), and
[SCHEMES.md](https://github.com/tale/prtui/blob/main/crates/prtui-tui/SCHEMES.md)
lists their authors and license.

<SchemeGallery />
