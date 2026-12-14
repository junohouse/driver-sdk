//! IR codes: how a driver writes them, how they reach an emitter, and how to check both.
//!
//! An emitter is only ever handed **Pronto hex**. Every provider of `ir_out` already speaks it
//! — a Global Caché, a USB blaster, a controller's own jack — and it carries its own carrier
//! frequency, so nothing else has to travel with it.
//!
//! What a driver *writes* in its `[ir]` table is whichever of three forms its source gave:
//!
//! | form | example | where it comes from |
//! |---|---|---|
//! | protocol | `"NEC1 134 5 15"` | a public database: device, subdevice, function |
//! | raw | `"raw 38000 2650 904 461 …"` | a capture: microseconds, mark first |
//! | Pronto | `"0000 006C 0022 0002 …"` | a manufacturer's sheet, or a code already rendered |
//!
//! `junodrv pack` renders the first two to Pronto, so the archive — and therefore core and the
//! emitter — only ever see Pronto. The protocol form is the one to prefer: `NEC1 134 5 15` can
//! be checked against the database it came from by reading it, where seventy hex words cannot.
//!
//! The protocol names and the D/S/F numbering are the ones IRP notation uses, which is what
//! IrScrutinizer, irdb and most published code lists already speak:
//!
//! - `NEC1 D F`, `NEC1 D S F` — S defaults to 255−D, which is plain NEC.
//! - `Sony12 D F`, `Sony15 D F`, `Sony20 D S F`.
//!
//! Numbers are decimal, or hex with `0x`. Anything else (RC5, RC6, Samsung, Kaseikyo…) is
//! captured and written raw until an encoder is worth adding.
//!
//! # Learning a code
//!
//! A database that lacks a key is the normal case, not the exception. Capture the key from the
//! device's own remote with anything that records IR — a Flipper Zero, an IrScrutinizer setup,
//! a Broadlink — and [`from_flipper`] (`junodrv ir <file.ir>`) turns the capture into lines for
//! the `[ir]` table: a protocol form when the capture decoded, raw when it did not. A Flipper's
//! `.ir` file is also the format of the public, CC0 Flipper-IRDB, so a database entry and a
//! learned key take the same path.
//!
//! # What an emitter does with one
//!
//! The Pronto header has two counts: an *intro* played once, and a *repeat* played while a key
//! is held. A `send` plays the intro — or the repeat once, when the intro is empty — and then
//! the repeat `repeats` more times; `start_repeat` plays the intro and then loops the repeat, or
//! the intro again when there is no repeat. The encoders here rely on exactly that:
//!
//! - NEC: the frame is the intro, the NEC "ditto" is the repeat, as a real NEC remote sends.
//! - Sony: three frames are the intro and one frame the repeat. Sony's own remotes never send
//!   fewer than three, and plenty of Sony receivers ignore a lone frame.
//! - raw: the capture is the intro and there is no repeat. A capture is already a whole press,
//!   and an emitter that only ever plays the intro still sends all of it.
//!
//! A port that cannot hold — `supports_repeat = false`, as an openHC controller declares — has no
//! `start_repeat` at all, so a driver offering `hold` is refused on it. A driver cannot see which
//! port it will be wired to; [`Rig::on_port`] is how to check it against one that cannot hold.

use crate::manifest::{ControlKind, Manifest};
use crate::proxy::ProxyRegistry;
use serde_json::Value;
use std::collections::BTreeMap;

/// The Pronto clock: one frequency unit is this many microseconds.
const PRONTO_UNIT: f64 = 0.241246;

/// Render any of the three forms to Pronto hex. Pronto is validated and returned unchanged.
pub fn to_pronto(code: &str) -> Result<String, String> {
    let code = code.trim();
    if is_pronto(code) {
        pronto_words(code)?;
        return Ok(code.to_string());
    }
    let mut parts = code.split_whitespace();
    let proto = parts.next().ok_or("empty code")?.to_ascii_lowercase();
    let nums = parts.map(number).collect::<Result<Vec<u64>, _>>()?;
    let n = |i: usize, max: u64| -> Result<u32, String> {
        let v = *nums
            .get(i)
            .ok_or_else(|| format!("`{code}`: too few numbers"))?;
        if v > max {
            return Err(format!("`{code}`: {v} is more than {max}"));
        }
        Ok(v as u32)
    };
    let arity = |want: &[usize]| -> Result<(), String> {
        if want.contains(&nums.len()) {
            Ok(())
        } else {
            Err(format!(
                "`{code}`: {proto} takes {want:?} numbers, not {}",
                nums.len()
            ))
        }
    };
    match proto.as_str() {
        "nec1" | "nec" => {
            arity(&[2, 3])?;
            let d = n(0, 255)?;
            let (s, f) = if nums.len() == 3 {
                (n(1, 255)?, n(2, 255)?)
            } else {
                (255 - d, n(1, 255)?)
            };
            Ok(nec1(d, s, f))
        }
        "sony12" => {
            arity(&[2])?;
            Ok(sony(n(1, 127)?, n(0, 31)?, 5, 0, 0))
        }
        "sony15" => {
            arity(&[2])?;
            Ok(sony(n(1, 127)?, n(0, 255)?, 8, 0, 0))
        }
        "sony20" => {
            arity(&[3])?;
            Ok(sony(n(2, 127)?, n(0, 31)?, 5, n(1, 255)?, 8))
        }
        "raw" => {
            let hz = *nums
                .first()
                .ok_or_else(|| format!("`{code}`: raw needs a frequency"))?;
            if !(10_000..=500_000).contains(&hz) {
                return Err(format!("`{code}`: {hz} Hz is not an IR carrier"));
            }
            let mut d: Vec<u32> = nums[1..].iter().map(|&v| v as u32).collect();
            if d.is_empty() || d.contains(&0) {
                return Err(format!("`{code}`: raw needs nonzero durations"));
            }
            // A capture ends on its last mark; the gap after it was never recorded.
            // ponytail: fixed 100 ms tail, enough for every protocol here; take it from the
            // capture if a device turns out to need its own frame period on a hold.
            if d.len() % 2 == 1 {
                d.push(100_000);
            }
            Ok(pronto(hz as f64, &d, &[]))
        }
        _ => Err(format!(
            "`{code}`: not Pronto, and `{proto}` is not a protocol this knows \
             (NEC1, Sony12, Sony15, Sony20, raw)"
        )),
    }
}

fn number(s: &str) -> Result<u64, String> {
    let s = s.trim_start_matches('-'); // raw lists sometimes sign their spaces
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => s.parse(),
    }
    .map_err(|_| format!("`{s}` is not a number"))
}

/// Looks like Pronto: hex words, learned-format header. Not a full check — see [`pronto_words`].
pub fn is_pronto(s: &str) -> bool {
    s.starts_with("0000 ")
        && s.split_whitespace()
            .all(|w| w.len() == 4 && w.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Parse and check a Pronto code: the counts in the header must match the words after it, and
/// no burst may be zero — an emitter given either plays garbage or nothing, and says neither.
pub fn pronto_words(s: &str) -> Result<Vec<u16>, String> {
    let w = s
        .split_whitespace()
        .map(|x| u16::from_str_radix(x, 16).map_err(|_| format!("`{x}` is not a Pronto word")))
        .collect::<Result<Vec<_>, _>>()?;
    if w.len() < 6 || w[0] != 0 {
        return Err("Pronto must start `0000` (learned format) and hold at least one burst".into());
    }
    if w[1] == 0 {
        return Err("Pronto carrier word is zero".into());
    }
    let pairs = (w[2] as usize) + (w[3] as usize);
    if pairs == 0 || w.len() != 4 + 2 * pairs {
        return Err(format!(
            "Pronto header promises {} + {} bursts, the code carries {} words after it",
            w[2],
            w[3],
            w.len() - 4
        ));
    }
    if w[4..].contains(&0) {
        return Err("Pronto has a zero-length burst".into());
    }
    Ok(w)
}

/// Durations in microseconds, mark first, even length each.
fn pronto(hz: f64, intro: &[u32], repeat: &[u32]) -> String {
    let code = (1e6 / (hz * PRONTO_UNIT)).round() as u16;
    let period = code as f64 * PRONTO_UNIT;
    let mut w = vec![0, code, (intro.len() / 2) as u16, (repeat.len() / 2) as u16];
    w.extend(
        intro
            .iter()
            .chain(repeat)
            .map(|&us| ((us as f64 / period).round() as u16).max(1)),
    );
    w.iter()
        .map(|x| format!("{x:04X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `{38.4k,564}<1,-1|1,-3>(16,-8,D:8,S:8,F:8,~F:8,1,^108m,(16,-4,1,^108m)*)`
fn nec1(d: u32, s: u32, f: u32) -> String {
    const T: u32 = 564;
    let mut frame = vec![16 * T, 8 * T];
    for byte in [d, s, f, !f & 0xFF] {
        for i in 0..8 {
            frame.extend([T, if byte >> i & 1 == 1 { 3 * T } else { T }]);
        }
    }
    frame.push(T);
    let used: u32 = frame.iter().sum();
    frame.push(108_000 - used);
    let ditto = [16 * T, 4 * T, T, 108_000 - 21 * T];
    pronto(38_400.0, &frame, &ditto)
}

/// `{40k,600}<1,-1|2,-1>(4,-1,F:7,D:n,S:m,^45m)` — 12, 15 and 20 bits are the same frame.
fn sony(f: u32, d: u32, d_bits: u32, s: u32, s_bits: u32) -> String {
    const T: u32 = 600;
    let mut frame = vec![4 * T, T];
    for (v, bits) in [(f, 7), (d, d_bits), (s, s_bits)] {
        for i in 0..bits {
            frame.extend([if v >> i & 1 == 1 { 2 * T } else { T }, T]);
        }
    }
    // ^45m: the frame starts every 45 ms, so its last gap is whatever is left of that.
    let last = frame.len() - 1;
    let before: u32 = frame[..last].iter().sum();
    frame[last] = 45_000 - before;
    let intro = [frame.as_slice(), &frame, &frame].concat();
    pronto(40_000.0, &intro, &frame)
}

/// Turn a Flipper Zero `.ir` file — a capture, or an entry from the CC0 Flipper-IRDB — into
/// `(name, code)` pairs in the forms [`to_pronto`] reads. A signal in a protocol this has no
/// encoder for comes back as an `Err` naming it, so the caller can say which keys to capture raw.
pub fn from_flipper(src: &str) -> Vec<(String, Result<String, String>)> {
    let mut out = Vec::new();
    let mut cur: BTreeMap<&str, &str> = BTreeMap::new();
    let mut flush = |cur: &mut BTreeMap<&str, &str>| {
        if let Some(name) = cur.get("name") {
            out.push((name.to_string(), flipper_signal(cur)));
        }
        cur.clear();
    };
    for line in src.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == "name" {
            flush(&mut cur);
        }
        cur.insert(k, v);
    }
    flush(&mut cur);
    out
}

fn flipper_signal(s: &BTreeMap<&str, &str>) -> Result<String, String> {
    let get = |k: &str| s.get(k).copied().ok_or_else(|| format!("no `{k}`"));
    if get("type")? == "raw" {
        return Ok(format!("raw {} {}", get("frequency")?, get("data")?));
    }
    // Flipper writes both fields as four little-endian bytes.
    let le = |k: &str| -> Result<u32, String> {
        let b = get(k)?
            .split_whitespace()
            .map(|x| u8::from_str_radix(x, 16).map_err(|_| format!("bad `{k}`")))
            .collect::<Result<Vec<u8>, _>>()?;
        Ok(b.iter().rev().fold(0, |a, &x| a << 8 | x as u32))
    };
    let (a, c) = (le("address")?, le("command")?);
    match get("protocol")? {
        "NEC" => Ok(format!("NEC1 {} {}", a & 0xFF, c & 0xFF)),
        "NECext" if c >> 8 == !c & 0xFF => Ok(format!("NEC1 {} {} {}", a & 0xFF, a >> 8, c & 0xFF)),
        "SIRC" => Ok(format!("Sony12 {} {}", a & 0x1F, c & 0x7F)),
        "SIRC15" => Ok(format!("Sony15 {} {}", a & 0xFF, c & 0x7F)),
        "SIRC20" => Ok(format!(
            "Sony20 {} {} {}",
            a & 0x1F,
            a >> 5 & 0xFF,
            c & 0x7F
        )),
        p => Err(format!("{p} has no encoder here yet; capture this key raw")),
    }
}

/// A `commands.toml` with every `[ir]` code rendered to Pronto, ready to go in an archive.
///
/// Returned unchanged — byte for byte, comments and all — when every code already is Pronto,
/// so a driver that ships Pronto packs exactly what it wrote.
pub fn compile(src: &str) -> Result<String, String> {
    let mut doc: toml::Table = toml::from_str(src).map_err(|e| e.to_string())?;
    let Some(codes) = doc
        .get_mut("ir")
        .and_then(|i| i.as_table_mut())
        .and_then(|i| i.get_mut("codes"))
        .and_then(|c| c.as_table_mut())
    else {
        return Ok(src.to_string());
    };
    let mut changed = false;
    let mut errs = Vec::new();
    for (name, v) in codes.iter_mut() {
        let Some(s) = v.as_str() else {
            errs.push(format!("ir code `{name}` is not a string"));
            continue;
        };
        match to_pronto(s) {
            Ok(p) if p == s.trim() => {}
            Ok(p) => {
                *v = toml::Value::String(p);
                changed = true;
            }
            Err(e) => errs.push(format!("ir code `{name}`: {e}")),
        }
    }
    if !errs.is_empty() {
        return Err(errs.join("\n"));
    }
    if !changed {
        return Ok(src.to_string());
    }
    doc.get_mut("ir")
        .and_then(|i| i.as_table_mut())
        .unwrap()
        .insert("format".into(), "pronto".into());
    toml::to_string(&doc).map_err(|e| e.to_string())
}

/// What one proxy command puts on the wire, as a fake `ir_out` port received it.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub control: u32,
    /// The `ir_out` command: `send`, `start_repeat`, `stop_repeat`.
    pub invoke: String,
    /// The Pronto handed over, already checked to be one.
    pub code: Option<String>,
    pub args: BTreeMap<String, Value>,
}

/// A declarative IR driver wired to a fake `ir_out` port.
///
/// Goes the way core's declarative runtime goes — the proxy contract checks the call, the
/// command table maps it, `{param}` is substituted, a code name resolves against `[ir]` — and
/// then the port does what a real one would: refuses a call its contract does not have, and
/// refuses a `code` that is not Pronto. That last refusal is the one that matters, because it
/// is the only symptom an unresolved code name has on a real emitter.
pub struct Rig {
    pub manifest: Manifest,
    spec: toml::Table,
    registry: ProxyRegistry,
    /// The fake port's own `ir_out` capabilities. Empty is the contract's defaults.
    port: BTreeMap<String, Value>,
}

impl Rig {
    /// `commands` is the driver's `commands.toml` as written; it is compiled here as it would be
    /// packed.
    pub fn new(manifest: Manifest, commands: &str) -> Result<Rig, String> {
        let spec = toml::from_str(&compile(commands)?).map_err(|e| e.to_string())?;
        Ok(Rig {
            manifest,
            spec,
            registry: ProxyRegistry::bundled().map_err(|e| e.to_string())?,
            port: BTreeMap::new(),
        })
    }

    /// Wire the driver to a port with these `ir_out` capabilities instead of the defaults —
    /// `json!({ "supports_repeat": false })` for an openHC controller, which cannot hold a key.
    pub fn on_port(mut self, caps: Value) -> Rig {
        self.port = caps
            .as_object()
            .map(|m| m.clone().into_iter().collect())
            .unwrap_or_default();
        self
    }

    /// Load driver `id` from a package directory: its manifest from `manifest.toml` or
    /// `manifests/`, its table from `commands/<id>.toml` or `commands.toml`.
    #[cfg(feature = "pack")]
    pub fn load(dir: &std::path::Path, id: &str) -> Result<Rig, String> {
        let mut paths = vec![dir.join("manifest.toml")];
        if let Ok(rd) = std::fs::read_dir(dir.join("manifests")) {
            paths.extend(rd.filter_map(Result::ok).map(|e| e.path()));
        }
        let manifest = paths
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .filter_map(|s| Manifest::parse(&s).ok())
            .find(|m| m.driver.id == id)
            .ok_or_else(|| format!("no manifest for `{id}` in {}", dir.display()))?;
        let commands = crate::package::commands_path(dir, id)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .ok_or_else(|| format!("no commands table for `{id}`"))?;
        Rig::new(manifest, &commands)
    }

    fn commands(&self) -> Option<&toml::Table> {
        self.spec.get("command").and_then(|c| c.as_table())
    }

    fn codes(&self) -> Option<&toml::Table> {
        self.spec
            .get("ir")
            .and_then(|i| i.get("codes"))
            .and_then(|c| c.as_table())
    }

    /// Issue `cmd` to the proxy of type `proxy` and return what reached the port.
    pub fn press(&self, proxy: &str, cmd: &str, args: Value) -> Result<Sent, String> {
        let args: BTreeMap<String, Value> = match args {
            Value::Object(m) => m.into_iter().collect(),
            Value::Null => BTreeMap::new(),
            other => return Err(format!("args must be an object, not {other}")),
        };
        let decl = self
            .manifest
            .proxy
            .iter()
            .find(|p| p.ty == proxy)
            .ok_or_else(|| format!("{} declares no `{proxy}`", self.manifest.driver.id))?;
        let contract = self
            .registry
            .get(proxy)
            .ok_or_else(|| format!("no contract `{proxy}`"))?;
        let resolved = contract
            .resolve(&decl.capabilities)
            .map_err(|e| e.join("; "))?;
        contract
            .validate_call(&resolved, cmd, &args)
            .map_err(|e| format!("{proxy}.{cmd}: {e}"))?;

        let spec = self.commands().and_then(|c| c.get(cmd)).ok_or_else(|| {
            format!("`{cmd}` is offered but has no mapping — core would only warn")
        })?;
        let control = spec
            .get("control")
            .and_then(|v| v.as_integer())
            .ok_or(format!("`{cmd}` names no control"))? as u32;
        let invoke = spec
            .get("invoke")
            .and_then(|v| v.as_str())
            .ok_or(format!("`{cmd}` names no invoke"))?;
        let kind = self
            .manifest
            .control
            .iter()
            .find(|c| c.id == control)
            .map(|c| c.kind);
        if kind != Some(ControlKind::IrOut) {
            return Err(format!(
                "`{cmd}` invokes control {control}, which is not an ir_out port"
            ));
        }

        let mut out = BTreeMap::new();
        if let Some(a) = spec.get("args").and_then(|a| a.as_table()) {
            for (k, v) in a {
                let v: Value = serde_json::to_value(v).map_err(|e| e.to_string())?;
                out.insert(
                    k.clone(),
                    subst(&v, &args).map_err(|e| format!("`{cmd}`: {e}"))?,
                );
            }
        }
        // Core resolves a name it has and passes anything else through untouched.
        if let Some(Value::String(name)) = out.get("code")
            && let Some(code) = self
                .codes()
                .and_then(|c| c.get(name))
                .and_then(|c| c.as_str())
        {
            out.insert("code".into(), Value::String(code.to_string()));
        }

        // Now the port's side.
        let port = self.registry.get("ir_out").ok_or("no ir_out contract")?;
        let port_caps = port.resolve(&self.port).map_err(|e| e.join("; "))?;
        port.validate_call(&port_caps, invoke, &out)
            .map_err(|e| format!("ir_out refuses `{invoke}`: {e}"))?;
        let code = match out.get("code") {
            Some(Value::String(c)) => {
                pronto_words(c).map_err(|e| format!("ir_out refuses `{c}`: not a code ({e})"))?;
                let max = port_caps.cap("max_code_bytes").as_u64().unwrap_or(2048) as usize;
                if c.len() > max {
                    return Err(format!(
                        "`{cmd}`: code is {} bytes, ports take {max}",
                        c.len()
                    ));
                }
                Some(c.clone())
            }
            _ => None,
        };
        Ok(Sent {
            control,
            invoke: invoke.to_string(),
            code,
            args: out,
        })
    }

    /// Everything wrong with this driver that can be known without an emitter, and the keys it
    /// leaves out on purpose.
    ///
    /// An error is something that cannot work: a mapping for a command none of the driver's
    /// proxies has, a capability declared with nothing behind it, a code that is not one. A
    /// note is a key the contract allows and this table has no code for — `dpad home` on a
    /// remote with no Home button — which is often the honest answer and is reported so that
    /// it is a decision rather than an accident.
    pub fn check(&self) -> Report {
        let mut r = Report::default();
        let mapped: Vec<&String> = self
            .commands()
            .map(|c| c.keys().collect())
            .unwrap_or_default();
        let mut offered = Vec::new();
        for decl in &self.manifest.proxy {
            let Some(contract) = self.registry.get(&decl.ty) else {
                continue;
            };
            let Ok(resolved) = contract.resolve(&decl.capabilities) else {
                continue;
            };
            for (cmd, sig) in &contract.commands {
                if !resolved.supports(cmd) {
                    continue;
                }
                offered.push(cmd.clone());
                if !mapped.contains(&cmd) {
                    // Ungated commands are every device's; only a capability is a promise.
                    if let Some(cap) = &sig.requires {
                        r.errors.push(format!(
                            "{}: declares `{cap}` but `{cmd}` has no mapping",
                            decl.ty
                        ));
                    }
                    continue;
                }
                for args in self.sample_args(decl, cmd, sig, &resolved.caps) {
                    let label = format!(
                        "{}.{cmd} {}",
                        decl.ty,
                        Value::Object(args.clone().into_iter().collect())
                    );
                    match self.press(&decl.ty, cmd, Value::Object(args.into_iter().collect())) {
                        Ok(_) => {}
                        Err(e)
                            if e.contains("not a code")
                                && self.templated(cmd)
                                && cmd != "set_input" =>
                        {
                            r.notes
                                .push(format!("{label}: no code, the emitter will refuse it"))
                        }
                        Err(e) => r.errors.push(format!("{label}: {e}")),
                    }
                }
            }
        }
        for cmd in mapped {
            if !offered.contains(cmd) {
                r.errors.push(format!(
                    "`{cmd}` is mapped but no proxy of this driver offers it"
                ));
            }
        }
        r
    }

    fn templated(&self, cmd: &str) -> bool {
        self.commands()
            .and_then(|c| c.get(cmd))
            .and_then(|s| s.get("args"))
            .and_then(|a| a.get("code"))
            .and_then(|c| c.as_str())
            .is_some_and(|c| c.contains('{'))
    }

    /// One call per value a closed parameter can take, so every code a template can reach is
    /// tried. An input is a connection id, so it ranges over the proxy's own inputs.
    fn sample_args(
        &self,
        decl: &crate::manifest::ProxyDecl,
        cmd: &str,
        sig: &crate::proxy::schema::Signature,
        caps: &BTreeMap<String, Value>,
    ) -> Vec<BTreeMap<String, Value>> {
        let mut calls = vec![BTreeMap::new()];
        for (name, p) in &sig.params {
            let values: Vec<Value> = if cmd == "set_input" {
                self.manifest
                    .connection
                    .iter()
                    .filter(|c| {
                        c.dir == crate::host::Direction::Consumer
                            && c.proxy.is_none_or(|p| p == decl.id)
                    })
                    .map(|c| Value::from(c.id))
                    .collect()
            } else if !p.allowed(caps).is_empty() {
                p.allowed(caps).into_iter().map(Value::from).collect()
            } else if p.optional {
                continue;
            } else {
                vec![match p.ty {
                    crate::proxy::schema::ValueType::Bool => Value::Bool(true),
                    crate::proxy::schema::ValueType::String => Value::from("x"),
                    _ => Value::from(p.min.unwrap_or(0.0) as u64),
                }]
            };
            calls = calls
                .into_iter()
                .flat_map(|c| {
                    values.iter().map(move |v| {
                        let mut c = c.clone();
                        c.insert(name.clone(), v.clone());
                        c
                    })
                })
                .collect();
        }
        calls
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// Core's substitution, as far as IR needs it: `"{name}"` alone keeps its type, `{name}` inside
/// a string is rendered into it.
fn subst(v: &Value, args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let Value::String(s) = v else {
        return Ok(v.clone());
    };
    let get = |n: &str| {
        args.get(n)
            .cloned()
            .ok_or_else(|| format!("`{{{n}}}` was not supplied"))
    };
    if let Some(n) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}'))
        && !n.contains(['{', ':'])
    {
        return get(n);
    }
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let end = rest[i..].find('}').ok_or("unterminated `{`")? + i;
        match get(&rest[i + 1..end])? {
            Value::String(x) => out.push_str(&x),
            x => out.push_str(&x.to_string()),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(Value::String(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nec1_matches_the_published_rendering() {
        // NEC1 D=4 F=8 as IrScrutinizer renders it: 38.4 kHz, 34 intro pairs, ditto repeat.
        let p = to_pronto("NEC1 4 8").unwrap();
        let w = pronto_words(&p).unwrap();
        assert_eq!(&w[..4], &[0, 0x006C, 34, 2]);
        assert_eq!(&w[4..6], &[0x015A, 0x00AD]); // 9024 / 4512 µs
        // D=4: 0010 0000 LSB first, so the third bit is a one.
        assert_eq!(&w[6..12], &[0x0016, 0x0016, 0x0016, 0x0016, 0x0016, 0x0041]);
        assert_eq!(p, to_pronto("NEC1 4 251 8").unwrap(), "S defaults to 255-D");
        assert_eq!(p, to_pronto("nec 0x04 0x08").unwrap());
    }

    #[test]
    fn sony_sends_three_frames_then_repeats_one() {
        let w = pronto_words(&to_pronto("Sony12 1 21").unwrap()).unwrap();
        assert_eq!(&w[..4], &[0, 0x0068, 39, 13]); // 40 kHz; 13 pairs a frame
        assert_eq!(&w[4..6], &[0x0060, 0x0018]); // 2400 / 600 µs
        // F=21 = 1010100 LSB first: long, short, long, short, long, short, short.
        let marks: Vec<u16> = w[6..20].iter().step_by(2).copied().collect();
        assert_eq!(marks, [0x30, 0x18, 0x30, 0x18, 0x30, 0x18, 0x18]);
        assert_eq!(&w[4 + 78..], &w[4..4 + 26], "the repeat is the same frame");
        assert_eq!(
            pronto_words(&to_pronto("Sony15 48 21").unwrap()).unwrap()[3],
            16
        );
        assert_eq!(
            pronto_words(&to_pronto("Sony20 16 8 21").unwrap()).unwrap()[3],
            21
        );
    }

    #[test]
    fn raw_captures_become_the_intro_with_a_closing_gap() {
        let w = pronto_words(&to_pronto("raw 38000 2650 904 461").unwrap()).unwrap();
        assert_eq!(&w[..4], &[0, 0x006D, 2, 0]);
        assert_eq!(w[4], 101); // 2650 µs at 38 kHz
        assert!(w[7] > 3000, "100 ms tail appended to the odd capture");
    }

    /// A port that cannot hold has no `start_repeat`, so a driver offering `hold` fails `check`
    /// on it — the case of an openHC controller, which only sends.
    #[test]
    fn a_port_that_cannot_hold_refuses_a_hold() {
        let manifest = Manifest::parse(
            "[driver]\nid = \"t.ir\"\nname = \"T\"\nmanufacturer = \"T\"\nversion = \"1.0.0\"\nruntime = \"declarative\"\n[[proxy]]\nid = 1\ntype = \"tv\"\ncapabilities = { has_hold = true }\n[[control]]\nid = 1\nkind = \"ir_out\"\nname = \"IR\"\n",
        )
        .unwrap();
        let table = "command.volume_up = { control = 1, invoke = \"send\", args = { code = \"up\" } }\ncommand.volume_down = { control = 1, invoke = \"send\", args = { code = \"up\" } }\ncommand.mute_toggle = { control = 1, invoke = \"send\", args = { code = \"up\" } }\ncommand.hold = { control = 1, invoke = \"start_repeat\", args = { code = \"up\" } }\ncommand.release = { control = 1, invoke = \"stop_repeat\" }\n[ir]\ncodes.up = \"NEC1 4 2\"\n";
        let rig = Rig::new(manifest, table).unwrap();
        assert!(
            rig.check().errors.is_empty(),
            "fine on a port that can hold"
        );
        let errs = rig
            .on_port(serde_json::json!({ "supports_repeat": false }))
            .check()
            .errors;
        assert!(
            errs.iter()
                .any(|e| e.contains("hold") && e.contains("start_repeat")),
            "{errs:#?}"
        );
    }

    #[test]
    fn bad_codes_say_what_is_wrong() {
        assert!(
            to_pronto("NEC1 300 1")
                .unwrap_err()
                .contains("more than 255")
        );
        assert!(
            to_pronto("RC5 0 12")
                .unwrap_err()
                .contains("not a protocol")
        );
        assert!(to_pronto("Sony20 1 2").unwrap_err().contains("takes"));
        assert!(
            to_pronto("0000 006C 0001 0000 0010").is_err(),
            "header promises more"
        );
        assert!(
            to_pronto("0000 006C 0001 0000 0010 0000").is_err(),
            "zero burst"
        );
        assert!(to_pronto("power").is_err());
    }

    #[test]
    fn flipper_files_import_in_the_published_numbering() {
        let src = "Filetype: IR signals file\nVersion: 1\n#\nname: Power\ntype: parsed\nprotocol: NECext\naddress: 86 05 00 00\ncommand: 0F F0 00 00\n#\nname: Vol_up\ntype: parsed\nprotocol: SIRC20\naddress: 10 01 00 00\ncommand: 12 00 00 00\n#\nname: Odd\ntype: parsed\nprotocol: RC5\naddress: 00 00 00 00\ncommand: 0C 00 00 00\n#\nname: On\ntype: raw\nfrequency: 38000\nduty_cycle: 0.33\ndata: 2650 904 461\n";
        let got = from_flipper(src);
        assert_eq!(got[0], ("Power".into(), Ok("NEC1 134 5 15".into())));
        assert_eq!(got[1], ("Vol_up".into(), Ok("Sony20 16 8 18".into())));
        assert!(got[2].1.is_err());
        assert_eq!(got[3].1, Ok("raw 38000 2650 904 461".into()));
    }

    #[test]
    fn compile_leaves_pronto_tables_alone_and_renders_the_rest() {
        let pronto_only = "# comment kept\n[ir]\ncodes.a = \"0000 006C 0001 0000 0010 0010\"\n";
        assert_eq!(compile(pronto_only).unwrap(), pronto_only);
        let mixed = "[ir]\ncodes.power = \"NEC1 4 8\"\n";
        let out: toml::Table = toml::from_str(&compile(mixed).unwrap()).unwrap();
        assert!(is_pronto(out["ir"]["codes"]["power"].as_str().unwrap()));
        assert!(
            compile("[ir]\ncodes.x = \"RC5 1 2\"\n")
                .unwrap_err()
                .contains("`x`")
        );
    }
}
