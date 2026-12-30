use super::render::{self, Cell, Style, Table, Tone};
use serde_json::Value;

pub(super) fn show(queue: &Value, style: Style) -> String {
    let running = queue["running"].as_array().map_or(&[][..], Vec::as_slice);
    let waiting = queue["waiting"].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = String::new();
    if running.is_empty() {
        out.push_str("No work is running.\n");
    } else {
        out.push_str("Running\n");
        let mut table = Table::new(["WORK", "KIND", "LEVEL", "MACHINE", "UNTIL", "WHY"]);
        for entry in running {
            let item = &entry["work"];
            table.row([
                label(item),
                Cell::new(render::words(&item["kind"])),
                Cell::of(&item["level"]["name"]),
                Cell::of(&entry["nodeId"]),
                Cell::new(render::when(&entry["until"])),
                reason(entry),
            ]);
        }
        out.push_str(&table.render(style));
    }
    out.push('\n');
    if waiting.is_empty() {
        out.push_str("No work is waiting.\n");
    } else {
        out.push_str("Waiting\n");
        let mut table = Table::new(["TURN", "WORK", "KIND", "LEVEL", "WAIT", "WHY"]);
        for entry in waiting {
            let item = &entry["work"];
            table.row([
                Cell::of(&entry["position"]),
                label(item),
                Cell::new(render::words(&item["kind"])),
                Cell::of(&item["level"]["name"]),
                Cell::new(render::words(
                    entry.get("keptState").unwrap_or(&entry["reason"]),
                )),
                reason(entry),
            ]);
        }
        out.push_str(&table.render(style));
    }
    if queue["truncated"] == true {
        out.push_str("\nMore work exists.\n");
    }
    out
}

fn label(item: &Value) -> Cell {
    let name = item["name"].as_str().or_else(|| item["id"].as_str());
    match (name, item["replica"].as_u64().unwrap_or_default()) {
        (Some(name), replica) if replica > 0 => Cell::new(format!("{name} (copy {})", replica + 1)),
        (Some(name), _) => Cell::new(name),
        (None, _) => Cell::new("hidden"),
    }
}

fn reason(entry: &Value) -> Cell {
    let text = match entry["priorityInterruption"].as_str() {
        Some("notice") => "notice for higher priority work",
        Some("pausing") => "pausing for higher priority work",
        Some("paused") if entry["work"]["kind"] == "sandbox" => {
            "paused for higher priority work. Programs stopped. Restart them after resume."
        }
        Some("paused") => "paused for higher priority work",
        Some("stopping") => "stopping for higher priority work",
        Some("stopped") => "stopped for higher priority work",
        _ if entry["reason"] == "interruption_search_limit" => {
            "no safe interruption set found within the search limit"
        }
        _ => "-",
    };
    Cell::toned(text, Tone::Waiting)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn work_table_preserves_the_queue_order_and_explains_interruptions() {
        let queue = json!({
            "running": [{"work": {"name": "database"}, "priorityInterruption": "notice"}],
            "waiting": [
                {"work": {"name": "first sandbox", "kind": "sandbox"}, "position": 1, "reason": "resuming", "priorityInterruption": "paused"},
                {"work": {"name": "second sandbox"}, "position": 2, "reason": "interruption_search_limit"},
                {"work": {"name": "web"}, "reason": "room", "priorityInterruption": "stopped"}
            ],
        });
        let shown = show(&queue, Style::default());
        assert!(shown.contains("no safe interruption set found within the search limit"));
        assert!(shown.contains("notice for higher priority work"), "{shown}");
        assert!(shown.contains("paused for higher priority work"), "{shown}");
        assert!(shown.contains("Restart them after resume"), "{shown}");
        assert!(
            shown.contains("stopped for higher priority work"),
            "{shown}"
        );
        assert!(
            shown.find("first sandbox") < shown.find("second sandbox"),
            "{shown}"
        );
    }
}
