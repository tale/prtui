use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

fn main() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemes.tsv");
    println!("cargo:rerun-if-changed={}", source.display());

    let text = fs::read_to_string(&source).expect("reading schemes.tsv");
    let mut table = String::from("&[\n");
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.split('\t');
        let slug = fields.next().expect("a slug");
        let colors: Vec<_> =
            fields.next().unwrap_or_default().split(' ').collect();

        assert_eq!(colors.len(), 16, "{slug} needs sixteen colors");
        for color in &colors {
            assert!(
                color.len() == 6 && u32::from_str_radix(color, 16).is_ok(),
                "{slug} has a bad color: {color:?}"
            );
        }

        let base = colors.join(", 0x");
        let _ =
            writeln!(table, "    ({slug:?}, Scheme {{ base: [0x{base}] }}),");
    }

    table.push_str("]\n");
    let output = Path::new(&env::var("OUT_DIR").unwrap()).join("schemes.rs");
    fs::write(output, table).expect("writing scheme table");
}
