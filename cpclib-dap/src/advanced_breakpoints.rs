//! bemu's advanced breakpoints (`/api/breakpoints`, an extension to the
//! AMSpiriT-Lite API): what an editor asks for beyond an address.
//!
//! - source breakpoints with a condition, a hit count or a log message
//!   (execution breakpoints that stop, or for a log point only report);
//! - data breakpoints that stop on a read and/or write of an address;
//! - the program's and the launch configuration's watches (`TYPE=MEM`
//!   directives, `watchLabels`), reported without stopping.
//!
//! The emulator keeps one list, shared with the breakpoints a snapshot
//! brought: the ones armed here are named `cpclib:...`, and only those are
//! replaced when the editor changes its set.

use cpclib_runner::runner::emulator::amspiritlite_api::{Call, perform};
use cpclib_bemu_api as api;
use serde_json::{Value, json};

/// The prefix of the names of the breakpoints this adapter armed.
const OURS: &str = "cpclib:";

/// What this session armed through `/api/breakpoints`, as the internal
/// requests carried it.
#[derive(Debug, Default, Clone)]
pub(crate) struct Advanced {
    /// `setInstructionBreakpoints` entries with a condition, hit count or
    /// log message (`instructionReference`, `condition`, `after`,
    /// `logMessage`).
    pub exec: Vec<Value>,
    /// `cpclib/setDataBreakpoints` entries (`label`, `address`, `access`,
    /// `condition`, `after`).
    pub data: Vec<Value>,
    /// `cpclib/setWatches` entries (`label`, `address`, `read`, `write`).
    pub watches: Vec<Value>,
    /// `cpclib/setProgramBreakpoints` entries: the program's `BREAKPOINT`
    /// directives, whole (`/api/breakpoints` fields and a `label`).
    pub program: Vec<Value>,
    /// `cpclib/setManagerBreakpoints` entries: the breakpoint manager's,
    /// whole, with their `id` and `label`.
    pub manager: Vec<Value>,
    /// Raster breakpoints were armed here: `/api/raster_bp` is cleared when
    /// the set changes (it keeps no names), and only then.
    pub raster_armed: bool
}

/// Whether a `setInstructionBreakpoints` entry needs more than `/api/z80_bp`.
pub(crate) fn is_advanced(entry: &Value) -> bool {
    ["condition", "after", "logMessage"].iter().any(|key| entry.get(*key).is_some())
}

fn exec_name(index: usize) -> String {
    format!("{OURS}exec:{index}")
}

fn data_name(label: &str) -> String {
    format!("{OURS}data:{label}")
}

fn watch_name(label: &str) -> String {
    format!("{OURS}watch:{label}")
}

fn program_name(index: usize) -> String {
    format!("{OURS}program:{index}")
}

impl Advanced {
    /// The bodies of `POST /api/breakpoints`, with what each one is for (in
    /// a refusal).
    fn requests(&self) -> Vec<(String, Value)> {
        let mut requests = Vec::new();
        for (index, entry) in self.exec.iter().enumerate() {
            let address = entry
                .get("instructionReference")
                .and_then(Value::as_str)
                .and_then(crate::protocol::parse_address_reference)
                .unwrap_or(0);
            let mut body = json!({
                "kind": "exec",
                "addr": address,
                // A log point reports and goes on.
                "run": if entry.get("logMessage").is_some() { "watch" } else { "stop" },
                "name": exec_name(index)
            });
            copy_options(entry, &mut body);
            requests.push((format!("breakpoint at 0x{address:04X}"), body));
        }
        for entry in &self.data {
            let label = entry.get("label").and_then(Value::as_str).unwrap_or_default();
            let mut body = json!({
                "kind": "mem",
                "access": entry.get("access").and_then(Value::as_str).unwrap_or("w"),
                "addr": entry.get("address").and_then(Value::as_u64).unwrap_or(0),
                "run": "stop",
                "name": data_name(label)
            });
            copy_options(entry, &mut body);
            requests.push((format!("data breakpoint on {label}"), body));
        }
        for entry in &self.watches {
            let label = entry.get("label").and_then(Value::as_str).unwrap_or_default();
            let flag = |key: &str| entry.get(key).and_then(Value::as_bool).unwrap_or(false);
            let access = match (flag("read"), flag("write")) {
                (true, true) => api::BreakpointAccess::ReadWrite,
                (true, false) => api::BreakpointAccess::Read,
                _ => api::BreakpointAccess::Write
            };
            let watch = api::NewBreakpoint {
                kind: Some(api::BreakpointKind::Mem),
                access: Some(access),
                addr: Some(api::Int(entry.get("address").and_then(Value::as_u64).unwrap_or(0) as i64)),
                run: Some(api::BreakpointRun::Watch),
                name: Some(watch_name(label)),
                ..api::NewBreakpoint::default()
            };
            requests.push((format!("watch on {label}"), serde_json::to_value(watch).unwrap_or(Value::Null)));
        }
        let whole = |entry: &Value, name: String| {
            let mut body = entry.clone();
            if let Some(fields) = body.as_object_mut() {
                // ours, not bemu's: what the breakpoint is, what its log point says
                fields.remove("label");
                fields.remove("id");
                fields.remove("logMessage");
            }
            body["name"] = json!(name);
            body
        };
        for (index, entry) in self.program.iter().enumerate() {
            let label = entry.get("label").and_then(Value::as_str).unwrap_or_default();
            requests.push((format!("BREAKPOINT directive at {label}"), whole(entry, program_name(index))));
        }
        for entry in self.manager.iter().filter(|e| !is_raster(e)) {
            let label = entry.get("label").and_then(Value::as_str).unwrap_or_default();
            let id = entry.get("id").and_then(Value::as_u64).unwrap_or(0);
            requests.push((format!("breakpoint {label}"), whole(entry, format!("{OURS}manager:{id}"))));
        }
        requests
    }

    /// A directive sent whole, by its name.
    fn program_entry(&self, name: &str) -> Option<&Value> {
        let index = name.strip_prefix(&format!("{OURS}program:"))?.parse::<usize>().ok()?;
        self.program.get(index)
    }

    /// The label of a breakpoint sent whole (a directive's, the manager's)
    /// by its name.
    fn program_label(&self, name: &str) -> Option<&str> {
        if let Some(id) = name.strip_prefix(&format!("{OURS}manager:")).and_then(|id| id.parse::<u64>().ok()) {
            let entry = self.manager.iter().find(|e| e.get("id").and_then(Value::as_u64) == Some(id))?;
            return entry.get("label").and_then(Value::as_str);
        }
        self.program_entry(name)?.get("label").and_then(Value::as_str)
    }

    /// The manager's raster breakpoints: the query of each
    /// `POST /api/raster_bp` (`add=1`, so none replaces another), named by
    /// their label (bemu says it in the stop).
    fn raster_queries(&self) -> Vec<Vec<(&'static str, String)>> {
        self.manager
            .iter()
            .filter(|e| is_raster(e))
            .map(|entry| {
                let nop = entry.get("nop").and_then(number_of).unwrap_or(0);
                let mut query = vec![("add", "1".to_owned()), ("nop", nop.to_string())];
                if let Some(line) = entry.get("line").and_then(number_of) {
                    query.push(("line", line.to_string()));
                }
                if let Some(label) = entry.get("label").and_then(Value::as_str) {
                    query.push(("name", label.to_owned()));
                }
                query
            })
            .collect()
    }

    /// Replace the breakpoints armed here by the current set. Returns the
    /// refusals (a condition bemu does not understand, say), described.
    pub(crate) fn push(&mut self, endpoint: &str) -> std::io::Result<Vec<String>> {
        // Ours out, highest index first: each removal renumbers the ones
        // after it.
        let listed = perform(endpoint, &Call::get("/api/breakpoints"))?;
        let mut ours: Vec<u64> = serde_json::from_str::<api::Breakpoints>(&listed)
            .map(|listed| {
                listed
                    .advanced
                    .iter()
                    .filter(|b| b.name.as_deref().is_some_and(|n| n.starts_with(OURS)))
                    .map(|b| b.index)
                    .collect()
            })
            .unwrap_or_default();
        ours.sort_unstable_by(|a, b| b.cmp(a));
        for index in ours {
            perform(endpoint, &Call::delete("/api/breakpoints").query("index", index))?;
        }
        let mut refused = Vec::new();
        let rasters = self.raster_queries();
        if self.raster_armed || !rasters.is_empty() {
            perform(endpoint, &Call::post("/api/raster_bp").query("enable", 0))?;
            self.raster_armed = !rasters.is_empty();
            for query in rasters {
                let call = query.into_iter().fold(Call::post("/api/raster_bp"), |call, (key, value)| call.query(key, value));
                if let Ok(refusal) = serde_json::from_str::<api::ErrorReply>(&perform(endpoint, &call)?) {
                    refused.push(format!("bemu refused the raster breakpoint: {}", refusal.error));
                }
            }
        }
        for (what, body) in self.requests() {
            let answer = perform(endpoint, &Call::post("/api/breakpoints").body(body.to_string()))?;
            if let Ok(refusal) = serde_json::from_str::<api::ErrorReply>(&answer) {
                refused.push(format!("bemu refused the {what}: {}", refusal.error));
            }
        }
        Ok(refused)
    }

    /// The Debug Console line for a `watch` event (a watch or a log point
    /// reporting), or `None` for a breakpoint this session did not arm.
    pub(crate) fn report(&self, event: &Value) -> Option<String> {
        let name = event.get("name").and_then(Value::as_str)?;
        if let Some(index) = name.strip_prefix(&format!("{OURS}exec:")) {
            let entry = self.exec.get(index.parse::<usize>().ok()?)?;
            let message = entry.get("logMessage").and_then(Value::as_str)?;
            return Some(format!("{}\n", interpolate(message, event)));
        }
        // a directive whose red dot logs: its message
        if let Some(message) = self.program_entry(name).and_then(|entry| entry.get("logMessage")).and_then(Value::as_str) {
            return Some(format!("{}\n", interpolate(message, event)));
        }
        if let Some(label) = self.program_label(name) {
            return Some(match describe_access(event) {
                Some(access) => format!("{label}: {access} (PC {})\n", hex16(event.get("pc"))),
                None => format!("{label} (PC {})\n", hex16(event.get("pc")))
            });
        }
        let label = name.strip_prefix(&format!("{OURS}watch:"))?;
        Some(format!("{label}: {} (PC {})\n", describe_access(event)?, hex16(event.get("pc"))))
    }

    /// The `stopped` reason and description for a stop on a breakpoint
    /// armed here: a data breakpoint, told as one, with the access.
    pub(crate) fn stop(&self, event: &Value) -> Option<(&'static str, String)> {
        // A raster breakpoint: no name, the beam says which. bemu stops at the
        // first instruction boundary at or past the position, so the beam is
        // up to one instruction (7 NOPs at most) beyond the breakpoint: the
        // nearest one at or before it, on its line, is the one hit.
        if event.get("kind").and_then(Value::as_str) == Some("raster") {
            const LONGEST_INSTRUCTION_NOPS: u64 = 7;
            let beam = event.get("beam")?;
            let (line, nop) = (beam.get("line")?.as_u64()?, beam.get("nop")?.as_u64()?);
            // bemu names the one hit (`raster_names`), the label armed here;
            // else it is found by where the beam is.
            let named = event
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| self.manager.iter().any(|e| is_raster(e) && e.get("label").and_then(Value::as_str) == Some(*name)));
            let label = named.or_else(|| self
                .manager
                .iter()
                .filter(|e| is_raster(e))
                .filter_map(|e| Some((number_of(e.get("nop")?)?, e)))
                .filter(|(at, e)| {
                    *at <= nop
                        && nop - at <= LONGEST_INSTRUCTION_NOPS
                        && e.get("line").and_then(number_of).is_none_or(|l| l == line)
                })
                .max_by_key(|(at, _)| *at)
                .and_then(|(_, e)| e.get("label").and_then(Value::as_str)))
                .unwrap_or("raster");
            return Some(("breakpoint", format!("{label}: beam at line {line}, NOP {nop}")));
        }
        let name = event.get("name").and_then(Value::as_str)?;
        if let Some(label) = self.program_label(name) {
            // A memory or I/O directive; an execution one is a breakpoint stop.
            let access = describe_access(event)?;
            let reason = if event.get("kind").and_then(Value::as_str) == Some("io") { "breakpoint" } else { "data breakpoint" };
            return Some((reason, format!("{label}: {access}")));
        }
        let label = name.strip_prefix(&format!("{OURS}data:"))?;
        Some(("data breakpoint", format!("{label}: {}", describe_access(event)?)))
    }
}

impl Advanced {
    /// bemu's own list (`GET /api/breakpoints`, `GET /api/raster_bp`), each
    /// breakpoint said by what armed it: `owner` source, directive, data,
    /// watch, or emulator (the snapshot's, another tool's), with its hits.
    pub(crate) fn emulator_list(&self, endpoint: &str) -> std::io::Result<Value> {
        let read = |path: &'static str| -> std::io::Result<Value> {
            Ok(serde_json::from_str(&perform(endpoint, &Call::get(path))?).unwrap_or(Value::Null))
        };
        // As bemu's types say, then as JSON again for the view.
        let listed = read("/api/breakpoints")?;
        let raster = read("/api/raster_bp")?;
        let listed = serde_json::from_value::<api::Breakpoints>(listed.clone())
            .ok()
            .and_then(|typed| serde_json::to_value(typed).ok())
            .unwrap_or(listed);
        let raster = serde_json::from_value::<api::RasterBreakpoints>(raster.clone())
            .ok()
            .and_then(|typed| serde_json::to_value(typed).ok())
            .unwrap_or(raster);
        let advanced: Vec<Value> = listed
            .get("advanced")
            .and_then(Value::as_array)
            .map(|list| list.iter().map(|b| self.described(b)).collect())
            .unwrap_or_default();
        Ok(json!({
            "advanced": advanced,
            "addresses": listed.get("z80_bp").cloned().unwrap_or(json!([])),
            "raster": raster.get("breakpoints").cloned().unwrap_or(json!([]))
        }))
    }

    /// One of bemu's advanced breakpoints, with its owner and a label.
    fn described(&self, brk: &Value) -> Value {
        let name = brk.get("name").and_then(Value::as_str).unwrap_or_default();
        let rest = |prefix: &str| name.strip_prefix(&format!("{OURS}{prefix}:"));
        let (owner, label) = if let Some(index) = rest("exec") {
            let entry = index.parse::<usize>().ok().and_then(|i| self.exec.get(i));
            let label = entry
                .and_then(|e| e.get("instructionReference"))
                .and_then(Value::as_str)
                .unwrap_or(index)
                .to_owned();
            (if entry.is_some_and(|e| e.get("logMessage").is_some()) { "log point" } else { "source" }, label)
        }
        else if let Some(id) = rest("manager") {
            ("manager", id.to_owned())
        }
        else if let Some(label) = self.program_label(name) {
            ("directive", label.to_owned())
        }
        else if let Some(label) = rest("data") {
            ("data", label.to_owned())
        }
        else if let Some(label) = rest("watch") {
            ("watch", label.to_owned())
        }
        else {
            ("emulator", if name.is_empty() { "(unnamed)".to_owned() } else { name.to_owned() })
        };
        let mut described = brk.clone();
        described["owner"] = json!(owner);
        described["label"] = json!(label);
        described
    }
}

/// A number the manager keeps as a JSON number or as text (`"100"`).
fn number_of(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(crate::text::parse_number).map(u64::from))
}

fn is_raster(entry: &Value) -> bool {
    entry.get("kind").and_then(Value::as_str) == Some("raster")
}

fn copy_options(from: &Value, to: &mut Value) {
    for key in ["condition", "after"] {
        if let Some(value) = from.get(key) {
            to[key] = value.clone();
        }
    }
}

/// `write of #41 at #C000`.
fn describe_access(event: &Value) -> Option<String> {
    let access = event.get("access")?;
    let kind = access.get("type").and_then(Value::as_str).unwrap_or("access");
    let value = access.get("value").and_then(Value::as_u64).unwrap_or(0);
    // A memory or I/O breakpoint stops after the instruction that made the
    // access (as ACE's): the program is already on the next one, and after a
    // jump or a return somewhere else - which one it was, bemu says.
    let by = access
        .get("by")
        .map(|by| format!("{BY_THE_INSTRUCTION_AT}{}", hex16(Some(by))))
        .unwrap_or_default();
    Some(format!("{kind} of #{value:02X} at {}{by}", hex16(access.get("addr"))))
}

/// How a stop names the instruction that made the access, followed by its
/// address (`#4005`): the session places it in the source.
pub(crate) const BY_THE_INSTRUCTION_AT: &str = ", by the instruction at ";

/// A 16-bit value as bemu sends it (`"0x4002"`) or a number, as `#4002`.
fn hex16(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => {
            let digits = text.trim_start_matches("0x").trim_start_matches("0X");
            format!("#{}", digits.to_ascii_uppercase())
        },
        Some(Value::Number(number)) => format!("#{:04X}", number.as_u64().unwrap_or(0)),
        _ => "?".to_owned()
    }
}

/// A log message with its `{register}` parts replaced by the registers the
/// event carries (`{A}`, `{hl}`, `{PC}`); anything else in braces is kept.
fn interpolate(message: &str, event: &Value) -> String {
    let mut out = String::new();
    let mut rest = message;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}')
        else {
            rest = &rest[open..];
            break;
        };
        let name = &rest[open + 1..open + close];
        match event.get(name.trim().to_ascii_lowercase()) {
            Some(Value::Number(number)) => out.push_str(&format!("#{:02X}", number.as_u64().unwrap_or(0))),
            value @ Some(Value::String(_)) => out.push_str(&hex16(value)),
            _ => out.push_str(&rest[open..=open + close])
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> Advanced {
        Advanced {
            exec: vec![
                json!({ "instructionReference": "0x4002", "condition": "A == 3", "after": 1 }),
                json!({ "instructionReference": "0x4004", "logMessage": "A={A} HL={hl} at {PC} {nope}" }),
            ],
            data: vec![json!({ "label": "screen", "address": 0xC000, "access": "rw", "condition": "value == 2" })],
            watches: vec![json!({ "label": "count", "address": 0x8000, "read": false, "write": true })],
            program: vec![json!({
                "kind": "io", "access": "w", "run": "stop", "addr": 0x7f00, "mask": 0xff00, "size": 1,
                "value": 0x40, "valmask": 0xc0, "condition": "A = &55", "label": "ink"
            })],
            manager: vec![json!({
                "id": 3, "label": "TrackDone", "kind": "exec", "access": "rw", "run": "stop", "addr": 0xc03c,
                "mask": 0xffff, "size": 1, "value": 0, "valmask": 0, "condition": "BC=7 AND FlagC"
            })],
            raster_armed: false
        }
    }

    #[test]
    fn each_kind_becomes_its_breakpoint() {
        let bodies: Vec<Value> = set().requests().into_iter().map(|(_, body)| body).collect();
        assert_eq!(bodies, vec![
            json!({ "kind": "exec", "addr": 0x4002, "run": "stop", "name": "cpclib:exec:0", "condition": "A == 3", "after": 1 }),
            json!({ "kind": "exec", "addr": 0x4004, "run": "watch", "name": "cpclib:exec:1" }),
            json!({ "kind": "mem", "access": "rw", "addr": 0xC000, "run": "stop", "name": "cpclib:data:screen", "condition": "value == 2" }),
            json!({ "kind": "mem", "access": "w", "addr": 0x8000, "run": "watch", "name": "cpclib:watch:count" }),
            json!({
                "kind": "io", "access": "w", "run": "stop", "addr": 0x7f00, "mask": 0xff00, "size": 1,
                "value": 0x40, "valmask": 0xc0, "condition": "A = &55", "name": "cpclib:program:0"
            }),
            json!({
                "kind": "exec", "access": "rw", "run": "stop", "addr": 0xc03c, "mask": 0xffff, "size": 1,
                "value": 0, "valmask": 0, "condition": "BC=7 AND FlagC", "name": "cpclib:manager:3"
            }),
        ]);
        let mut rasters = set();
        rasters.manager.push(json!({ "id": 4, "label": "split", "kind": "raster", "line": 100, "nop": 10 }));
        assert_eq!(rasters.requests().len(), set().requests().len(), "a raster one is not an advanced breakpoint");
        let query = |pairs: &[(&'static str, &str)]| pairs.iter().map(|(k, v)| (*k, v.to_string())).collect::<Vec<_>>();
        assert_eq!(rasters.raster_queries(), vec![query(&[("add", "1"), ("nop", "10"), ("line", "100"), ("name", "split")])]);
        // bemu names the one hit: told by its name, wherever the beam is.
        let named = json!({ "kind": "raster", "name": "split", "beam": { "line": 120, "nop": 40, "x": 640, "y": 120 } });
        assert_eq!(rasters.stop(&named).unwrap().1, "split: beam at line 120, NOP 40");
        let stop = json!({ "kind": "raster", "beam": { "line": 100, "nop": 10, "x": 160, "y": 100 } });
        assert_eq!(rasters.stop(&stop).unwrap(), ("breakpoint", "split: beam at line 100, NOP 10".to_owned()));
        // Stopped at the end of the instruction that crossed the position.
        let late = json!({ "kind": "raster", "beam": { "line": 100, "nop": 13, "x": 208, "y": 100 } });
        assert_eq!(rasters.stop(&late).unwrap(), ("breakpoint", "split: beam at line 100, NOP 13".to_owned()));
        // Too far past it, or on another line: not that one.
        let far = json!({ "kind": "raster", "beam": { "line": 100, "nop": 30, "x": 480, "y": 100 } });
        assert_eq!(rasters.stop(&far).unwrap().1, "raster: beam at line 100, NOP 30");
        let other_line = json!({ "kind": "raster", "beam": { "line": 101, "nop": 10, "x": 160, "y": 101 } });
        assert_eq!(rasters.stop(&other_line).unwrap().1, "raster: beam at line 101, NOP 10");
        // A manager watch reports under its label.
        let watch = json!({ "name": "cpclib:manager:3", "pc": "0xc03c" });
        assert_eq!(set().report(&watch).unwrap(), "TrackDone (PC #C03C)\n");
    }

    #[test]
    fn plain_entries_stay_on_the_address_list() {
        assert!(!is_advanced(&json!({ "instructionReference": "0x4000" })));
        assert!(is_advanced(&json!({ "instructionReference": "0x4000", "after": 2 })));
    }

    #[test]
    fn reports_and_stops_are_described() {
        let set = set();
        let log = json!({ "name": "cpclib:exec:1", "a": 42, "hl": "0xc000", "pc": "0x4004" });
        assert_eq!(set.report(&log).unwrap(), "A=#2A HL=#C000 at #4004 {nope}\n");
        let access = json!({ "type": "write", "addr": "0x8000", "value": 7 });
        let watch = json!({ "name": "cpclib:watch:count", "pc": "0x4010", "access": access });
        assert_eq!(set.report(&watch).unwrap(), "count: write of #07 at #8000 (PC #4010)\n");
        assert_eq!(set.report(&json!({ "name": "screen" })), None, "not ours: a snapshot's");

        let stop = json!({ "name": "cpclib:data:screen", "access": { "type": "read", "addr": "0xc000", "value": 2 } });
        assert_eq!(set.stop(&stop).unwrap(), ("data breakpoint", "screen: read of #02 at #C000".to_owned()));
        assert_eq!(set.stop(&json!({ "name": "cpclib:exec:0" })), None, "a breakpoint stop");
        let out = json!({ "name": "cpclib:program:0", "kind": "io", "access": { "type": "write", "addr": "0x7f00", "value": 0x55 } });
        assert_eq!(set.stop(&out).unwrap(), ("breakpoint", "ink: write of #55 at #7F00".to_owned()));
    }
}
