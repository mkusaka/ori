use super::{Maximum, Stats};
use crate::output_error;
use fori_core::{HashKind, Id, Result};
use std::io::Write;

struct Row {
    name: String,
    value: String,
    unit: &'static str,
}
impl Row {
    fn title(name: &str) -> Self {
        Self { name: name.to_owned(), value: String::new(), unit: "" }
    }
    fn number(name: &str, n: u128, bytes: bool) -> Self {
        let (value, unit) = if bytes {
            if n > 1 << 30 {
                (format!("{}.{:02}", n >> 30, (n % (1 << 30)) / 10_737_419), "GiB")
            } else if n > 1 << 20 {
                binary(n + 5243, 20, "MiB")
            } else if n > 1024 {
                binary(n + 5, 10, "KiB")
            } else {
                (n.to_string(), "B")
            }
        } else if let Some((base, unit)) =
            [(1_000_000_000, "G"), (1_000_000, "M"), (1_000, "k")].into_iter().find(|(base, _)| n >= *base)
        {
            let rounded = n + base / 200;
            (format!("{}.{:02}", rounded / base, (rounded % base) / (base / 100)), unit)
        } else {
            (n.to_string(), "")
        };
        Self { name: name.to_owned(), value, unit }
    }
}
fn binary(n: u128, shift: u32, unit: &'static str) -> (String, &'static str) {
    (format!("{}.{:02}", n >> shift, ((n % (1 << shift)) * 100) >> shift), unit)
}

pub(super) fn render<H: HashKind>(stats: &Stats<H>, out: &mut Vec<u8>) -> Result<()> {
    let refs = stats.refs().into_iter().map(|(_, n)| u128::from(n)).sum();
    let mut rows = vec![Row::title("* References"), Row::number("  * Count", refs, false)];
    for (name, (_, n)) in ["Branches", "Tags", "Remotes", "Others"].into_iter().zip(stats.refs()) {
        rows.push(Row::number(&format!("    * {name}"), u128::from(n), false));
    }
    rows.push(Row::title(""));
    rows.push(Row::title("* Reachable objects"));
    let names = ["Commits", "Trees", "Blobs", "Tags"];
    for title in ["Count", "Inflated size", "Disk size"] {
        let bytes = title != "Count";
        let values = stats.objects().map(|(_, s)| {
            u128::from(match title {
                "Count" => s.count,
                "Inflated size" => s.inflated,
                _ => s.disk,
            })
        });
        rows.push(Row::number(&format!("  * {title}"), values.iter().sum(), bytes));
        for (name, n) in names.into_iter().zip(values) {
            rows.push(Row::number(&format!("    * {name}"), n, bytes));
        }
    }
    rows.push(Row::title(""));
    rows.push(Row::title("* Largest objects"));
    let mut ids: Vec<Id<H>> = Vec::new();
    for (name, (_, s)) in names.into_iter().zip(stats.objects()) {
        rows.push(Row::title(&format!("  * {name}")));
        let mut maximum = |desc: &str, m: &Maximum<H>, bytes| {
            let mut row = Row::number(desc, u128::from(m.value), bytes);
            if let Some(id) = m.id {
                ids.push(id);
                row.name = format!("{desc:<21} [{}]", ids.len());
            }
            rows.push(row);
        };
        maximum("    * Maximum size", &s.largest, true);
        match name {
            "Commits" => maximum("    * Maximum parents", &stats.parents, false),
            "Trees" => maximum("    * Maximum entries", &stats.entries, false),
            _ => (),
        }
    }
    let units = rows.iter().map(|r| r.unit.len()).max().unwrap_or_default();
    let mut width = rows.iter().map(|r| r.value.len()).max().unwrap_or_default();
    if width + units + 1 < 5 {
        width = 5usize.saturating_sub(units);
    }
    let cols = width + units + 1;
    writeln!(out, "| {:<25} | {:<cols$} |", "Repository structure", "Value").map_err(output_error)?;
    writeln!(out, "| {} | {} |", "-".repeat(25), "-".repeat(cols)).map_err(output_error)?;
    for row in rows {
        writeln!(out, "| {:<25} | {:>width$} {:<units$} |", row.name, row.value, row.unit).map_err(output_error)?;
    }
    if !ids.is_empty() {
        out.push(b'\n');
    }
    for (n, id) in (1..).zip(ids) {
        writeln!(out, "[{n}] {id}").map_err(output_error)?;
    }
    Ok(())
}
