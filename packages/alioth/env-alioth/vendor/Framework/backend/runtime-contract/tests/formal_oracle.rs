//! Formal oracle exchange: drive `Formal/Oracle.lean` once over a persistent
//! stdin/stdout line protocol and compare every result with the public Rust
//! refinement certificates.
//!
//! Boundaries: this test proves only that the two public certificate
//! implementations exchange the declared deterministic + adversarial inputs
//! identically on this protocol. It is not a universal equivalence proof over
//! arbitrary inputs, not a proof over the Decimal value domain beyond `i64`
//! intersection integers, and not a proof of PostgreSQL or production Rust
//! execution paths.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use runtime_contract::refinement::{
    quantize_unit_value, try_exact_unit_conversion, BalanceTransition, FieldBinding,
    FieldBindingCertificate, LockKind, MeasureTransition, MultiMeasureCertificate,
    MvRefreshCertificate, ObservedRefreshCertificate, ObservedRefreshEvent, RollupCertificate,
    RoundingMode, SnapshotExecutionCertificate, SnapshotIdentityCertificate, SnapshotState,
    SnapshotStep, StocktakeCalibrationCertificate, StocktakeCertificate, TransferCertificate,
    UnitConversionCertificate, UnitConversionInput, UnitConversionPolicy, UnlockResult,
};
use rust_decimal::Decimal;

const FIELD_CASES: usize = 512;
const IDENTITY_CASES: usize = 128;
const MV_CASES: usize = 256;
const STEP_CASES: usize = 32;
const SNAP_LENGTHS: [usize; 7] = [0, 1, 4, 5, 17, 100, 1000];
const SNAP_CASES_PER_LENGTH: usize = 16;
const SNAP_CASES: usize = SNAP_LENGTHS.len() * SNAP_CASES_PER_LENGTH;
const SNAPEXEC_CASES: usize = 32;
const OBSREF_CASES: usize = 128;
const BALANCE_CASES: usize = 256;
const TRANSFER_CASES: usize = 256;
const MEASURE_CASES: usize = 64;
const MULTIMEASURE_CASES: usize = 256;
const ROLLUP_CASES: usize = 256;
const STOCKTAKE_CASES: usize = 256;
const CALIBRATION_CASES: usize = 256;
const UNITCONVERSION_CASES: usize = 128;
const UNITQUANTIZE_CASES: usize = 128;
const TOTAL_CASES: usize = FIELD_CASES
    + IDENTITY_CASES
    + MV_CASES
    + STEP_CASES
    + SNAP_CASES
    + SNAPEXEC_CASES
    + OBSREF_CASES
    + BALANCE_CASES
    + TRANSFER_CASES
    + MEASURE_CASES
    + MULTIMEASURE_CASES
    + ROLLUP_CASES
    + STOCKTAKE_CASES
    + CALIBRATION_CASES
    + UNITCONVERSION_CASES
    + UNITQUANTIZE_CASES;

const U64_BOUNDARY: [u64; 14] = [
    0,
    1,
    2,
    3,
    7,
    255,
    65535,
    1 << 32,
    (1 << 63) - 1,
    1 << 63,
    (1 << 63) + 1,
    u64::MAX - 1,
    u64::MAX,
    u64::MAX / 3,
];

const I64_BOUNDARY: [i64; 15] = [
    0,
    1,
    -1,
    2,
    -2,
    127,
    -128,
    i32::MIN as i64,
    i32::MAX as i64,
    i64::MIN,
    i64::MIN + 1,
    i64::MAX - 1,
    i64::MAX,
    9_007_199_254_740_993,
    -9_007_199_254_740_993,
];

const CURATED_STRINGS: [&str; 16] = [
    "",
    "0",
    "1",
    "a",
    "A",
    " ",
    " a ",
    "a ",
    "a\u{0}b",
    "é",
    "e\u{301}",
    "命名空间",
    "凭据",
    "🚀",
    "snapshot-a",
    "很长的绑定-component-0123456789-abcdefghijklmnopqrstuvwxyz",
];

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}

fn hex(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        write!(&mut out, "{byte:02x}").expect("hex write");
    }
    out
}

fn bool_lit(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn parse_bool(value: &str) -> bool {
    match value {
        "true" => true,
        "false" => false,
        other => panic!("unexpected oracle bool {other:?}"),
    }
}

fn parse_u64(value: &str) -> u64 {
    value
        .parse()
        .unwrap_or_else(|_| panic!("unexpected oracle u64 {value:?}"))
}

fn step_code(step: &SnapshotStep<u64>) -> String {
    match step {
        SnapshotStep::Write(token) => format!("W:{token}"),
        SnapshotStep::Acquire => "A".to_owned(),
        SnapshotStep::Publish => "P".to_owned(),
    }
}

fn push_state_fields(fields: &mut Vec<String>, state: &SnapshotState<u64>) {
    fields.push(state.source.to_string());
    fields.push(state.mv.to_string());
    fields.push(bool_lit(state.locked).to_owned());
    fields.push(match state.active {
        Some(token) => token.to_string(),
        None => "-".to_owned(),
    });
}

fn parse_state_response(tag: &str, fields: &[String]) -> Option<SnapshotState<u64>> {
    assert_eq!(fields[0], tag, "unexpected tag in {fields:?}");
    if fields.len() == 2 && fields[1] == "none" {
        return None;
    }
    assert_eq!(fields.len(), 5, "unexpected state response: {fields:?}");
    let active = if fields[4] == "-" {
        None
    } else {
        Some(parse_u64(&fields[4]))
    };
    Some(SnapshotState {
        source: parse_u64(&fields[1]),
        mv: parse_u64(&fields[2]),
        locked: parse_bool(&fields[3]),
        active,
    })
}

fn formal_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Formal")
}

struct Oracle {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    exchanges: usize,
}

impl Oracle {
    fn spawn() -> Self {
        let formal = formal_dir();
        let mut child = Command::new("lake")
            .args(["env", "lean", "--run", "Oracle.lean"])
            .current_dir(&formal)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn lake env lean --run Oracle.lean");
        let stdin = BufWriter::new(child.stdin.take().expect("oracle stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("oracle stdout"));
        Self {
            child,
            stdin,
            stdout,
            exchanges: 0,
        }
    }

    fn exchange(&mut self, request: &str) -> String {
        self.stdin
            .write_all(request.as_bytes())
            .expect("write oracle request");
        self.stdin.write_all(b"\n").expect("write oracle newline");
        self.stdin.flush().expect("flush oracle request");
        let mut response = String::new();
        let read = self
            .stdout
            .read_line(&mut response)
            .expect("read oracle response");
        assert!(read > 0, "oracle closed stdout after request {request}");
        assert!(response.ends_with('\n'), "unterminated oracle response");
        response.pop();
        if response.ends_with('\r') {
            response.pop();
        }
        self.exchanges += 1;
        response
    }

    fn request_fields(&mut self, request: &str) -> Vec<String> {
        let response = self.exchange(request);
        assert!(
            !response.starts_with("ERR\t"),
            "oracle rejected request {request}: {response}"
        );
        response.split('\t').map(ToOwned::to_owned).collect()
    }

    fn finish(mut self) {
        drop(self.stdin);
        drop(self.stdout);
        let status = self.child.wait().expect("wait for formal oracle");
        assert!(status.success(), "formal oracle exited with {status}");
    }
}

fn check_count(oracle: &Oracle, before: usize, expected: usize, label: &str) {
    assert_eq!(
        oracle.exchanges - before,
        expected,
        "{label} declared case count mismatch"
    );
}

fn pick_u64(rng: &mut SplitMix64) -> u64 {
    if rng.below(3) == 0 {
        U64_BOUNDARY[rng.below(U64_BOUNDARY.len())]
    } else {
        rng.next_u64()
    }
}

fn pick_i64(rng: &mut SplitMix64) -> i64 {
    if rng.below(3) == 0 {
        I64_BOUNDARY[rng.below(I64_BOUNDARY.len())]
    } else {
        rng.next_u64() as i64
    }
}

fn checked_i64(value: i128) -> Option<i64> {
    if value >= i128::from(i64::MIN) && value <= i128::from(i64::MAX) {
        Some(value as i64)
    } else {
        None
    }
}

fn random_text(rng: &mut SplitMix64) -> String {
    const CHARS: [char; 14] = [
        'a', 'Z', '0', '-', '_', ' ', '中', '文', 'é', '\u{301}', '🚀', '\u{0}', '\t', '\n',
    ];
    match rng.below(10) {
        0 => String::new(),
        1 => CURATED_STRINGS[rng.below(CURATED_STRINGS.len())].to_owned(),
        2..=7 => {
            let len = rng.below(24);
            let mut out = String::new();
            for _ in 0..len {
                out.push(CHARS[rng.below(CHARS.len())]);
            }
            out
        }
        _ => {
            let len = 64 + rng.below(128);
            let mut out = String::with_capacity(len);
            for _ in 0..len {
                out.push(CHARS[rng.below(CHARS.len())]);
            }
            out
        }
    }
}

fn binding_from_pool(index: usize) -> [String; 5] {
    let mut out: [String; 5] = Default::default();
    for (slot, value) in out.iter_mut().enumerate() {
        *value = CURATED_STRINGS[(index + slot * 3) % CURATED_STRINGS.len()].to_owned();
    }
    out
}

fn random_binding(rng: &mut SplitMix64) -> [String; 5] {
    let mut out: [String; 5] = Default::default();
    for value in &mut out {
        *value = random_text(rng);
    }
    out
}

fn obsref_lane_code(lane: LockKind) -> &'static str {
    match lane {
        LockKind::Plan => "plan",
        LockKind::Title => "title",
    }
}

fn obsref_result_code(result: UnlockResult) -> &'static str {
    match result {
        UnlockResult::Ok => "ok",
        UnlockResult::ReturnedFalse => "false",
        UnlockResult::Error => "error",
    }
}

fn obsref_event_code(event: &ObservedRefreshEvent) -> String {
    match event {
        ObservedRefreshEvent::Lock(lane) => format!("L:{}", obsref_lane_code(*lane)),
        ObservedRefreshEvent::BeginTx(lane) => format!("B:{}", obsref_lane_code(*lane)),
        ObservedRefreshEvent::Refresh => "R".to_owned(),
        ObservedRefreshEvent::Commit => "C".to_owned(),
        ObservedRefreshEvent::Unlock { lane, result } => format!(
            "U:{}:{}",
            obsref_lane_code(*lane),
            obsref_result_code(*result)
        ),
        ObservedRefreshEvent::Close => "X".to_owned(),
    }
}

fn snapshot_states() -> [SnapshotState<u64>; 8] {
    [
        SnapshotState::unlocked(0, 0),
        SnapshotState::unlocked(u64::MAX, 1),
        SnapshotState {
            source: 7,
            mv: 0,
            locked: true,
            active: Some(7),
        },
        SnapshotState {
            source: u64::MAX,
            mv: 42,
            locked: true,
            active: Some(u64::MAX),
        },
        SnapshotState {
            source: 5,
            mv: 5,
            locked: true,
            active: None,
        },
        SnapshotState {
            source: 9,
            mv: 9,
            locked: false,
            active: Some(9),
        },
        SnapshotState {
            source: 3,
            mv: 4,
            locked: true,
            active: Some(2),
        },
        SnapshotState::unlocked(1, u64::MAX),
    ]
}

fn random_snapshot_state(rng: &mut SplitMix64) -> SnapshotState<u64> {
    SnapshotState {
        source: pick_u64(rng),
        mv: pick_u64(rng),
        locked: rng.bool(),
        active: if rng.bool() {
            Some(pick_u64(rng))
        } else {
            None
        },
    }
}

fn random_steps(rng: &mut SplitMix64, len: usize) -> Vec<SnapshotStep<u64>> {
    (0..len)
        .map(|_| match rng.below(3) {
            0 => SnapshotStep::Write(pick_u64(rng)),
            1 => SnapshotStep::Acquire,
            _ => SnapshotStep::Publish,
        })
        .collect()
}

fn curated_pattern(pattern: usize, len: usize) -> Vec<SnapshotStep<u64>> {
    (0..len)
        .map(|index| match pattern {
            0 => SnapshotStep::Acquire,
            1 => SnapshotStep::Publish,
            2 => SnapshotStep::Write(U64_BOUNDARY[index % U64_BOUNDARY.len()]),
            3 => {
                if index % 2 == 0 {
                    SnapshotStep::Acquire
                } else {
                    SnapshotStep::Publish
                }
            }
            4 => match index % 4 {
                0 | 1 => SnapshotStep::Acquire,
                _ => SnapshotStep::Publish,
            },
            5 => match index % 4 {
                0 => SnapshotStep::Acquire,
                1 => SnapshotStep::Write(0),
                2 => SnapshotStep::Publish,
                _ => SnapshotStep::Write(u64::MAX),
            },
            6 => match index % 4 {
                0 | 2 => SnapshotStep::Publish,
                _ => SnapshotStep::Acquire,
            },
            _ => match index % 8 {
                0 | 3 | 4 => SnapshotStep::Acquire,
                1 | 5 | 6 => SnapshotStep::Publish,
                2 => SnapshotStep::Write(U64_BOUNDARY[(index / 8) % U64_BOUNDARY.len()]),
                _ => SnapshotStep::Write(u64::MAX),
            },
        })
        .collect()
}

fn measure_triplet(rng: &mut SplitMix64, small_valid: bool) -> (i64, i64, i64) {
    if small_valid {
        let before = (rng.next_u64() % 2001) as i64 - 1000;
        let delta = (rng.next_u64() % 2001) as i64 - 1000;
        (before, delta, before + delta)
    } else {
        let before = pick_i64(rng);
        let delta = pick_i64(rng);
        let after = if rng.bool() {
            checked_i64(i128::from(before) + i128::from(delta)).unwrap_or_else(|| pick_i64(rng))
        } else {
            pick_i64(rng)
        };
        (before, delta, after)
    }
}

fn decimal_i64(value: i64) -> Decimal {
    Decimal::from(value)
}

fn d(value: &str) -> Decimal {
    value.parse().expect("decimal literal")
}

fn push_decimal_parts(fields: &mut Vec<String>, value: Decimal) {
    fields.push(value.mantissa().to_string());
    fields.push(value.scale().to_string());
}

fn rounding_code(mode: RoundingMode) -> &'static str {
    match mode {
        RoundingMode::HalfEven => "halfEven",
        RoundingMode::TowardZero => "towardZero",
    }
}

/// Fail-closed toolchain probe: a missing `lake`, a non-zero `--version`, or a
/// spawn error MUST make the oracle test fail rather than silently skip.
fn probe_lake(program: &str, cwd: &Path) -> Result<(), String> {
    match Command::new(program)
        .arg("--version")
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "`{program} --version` failed in {}: {status}",
            cwd.display()
        )),
        Err(error) => Err(format!(
            "failed to execute `{program} --version` in {}: {error}",
            cwd.display()
        )),
    }
}

#[test]
fn oracle_probe_fails_closed_on_missing_broken_or_unspawnable_toolchain() {
    let formal = formal_dir();
    let missing = std::env::temp_dir().join(format!(
        "alioth-oracle-missing-lake-{}-{}",
        std::process::id(),
        "not-present"
    ));
    let _ = std::fs::remove_file(&missing);
    assert!(
        probe_lake(missing.to_string_lossy().as_ref(), &formal).is_err(),
        "missing lake MUST fail closed, not skip"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "alioth-oracle-probe-fixture-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create oracle probe fixture dir");
        let nonzero = dir.join("lake-nonzero");
        std::fs::write(&nonzero, "#!/bin/sh\nexit 7\n").expect("write nonzero lake fixture");
        std::fs::set_permissions(&nonzero, std::fs::Permissions::from_mode(0o755))
            .expect("chmod nonzero lake fixture");
        assert!(
            probe_lake(nonzero.to_string_lossy().as_ref(), &formal).is_err(),
            "non-zero lake --version MUST fail closed"
        );
        let unspawnable = dir.join("lake-not-executable");
        std::fs::write(&unspawnable, "not an executable").expect("write unspawnable fixture");
        std::fs::set_permissions(&unspawnable, std::fs::Permissions::from_mode(0o644))
            .expect("chmod unspawnable fixture");
        assert!(
            probe_lake(unspawnable.to_string_lossy().as_ref(), &formal).is_err(),
            "spawn failure MUST fail closed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn oracle_exchanges_declared_formal_certificate_cases() {
    probe_lake("lake", &formal_dir()).expect(
        "formal_oracle requires a working Lean `lake` toolchain (fail-closed; install elan and run `cd Formal && lake build`)",
    );

    let mut oracle = Oracle::spawn();
    let mut rng = SplitMix64::new(0x0A11_07F0_0A0E_2026);
    let mut saw_valid = false;
    let mut saw_invalid = false;
    let mut saw_conflict = false;
    let mut saw_no_conflict = false;
    let mut saw_some = false;
    let mut saw_none = false;

    // 1. Arbitrary UTF-8 Field bindings: valid replay and scope conflict.
    let before = oracle.exchanges;
    for i in 0..FIELD_CASES {
        let (existing, incoming) = if i < 128 {
            let existing = binding_from_pool(i);
            let mut incoming = existing.clone();
            match i % 4 {
                0 => {}
                1 => incoming[1] = format!("{}!", existing[1]),
                2 => incoming[0] = format!("{}!", existing[0]),
                _ => incoming[2] = format!("{}!", existing[2]),
            }
            (existing, incoming)
        } else {
            let existing = random_binding(&mut rng);
            let mut incoming = match rng.below(4) {
                0 => existing.clone(),
                1 => {
                    let mut clone = existing.clone();
                    clone[1] = format!("{}!", existing[1]);
                    clone
                }
                2 => {
                    let mut clone = existing.clone();
                    clone[0] = format!("{}!", existing[0]);
                    clone
                }
                _ => random_binding(&mut rng),
            };
            if rng.bool() && incoming == existing {
                incoming[4] = format!("{}!", existing[4]);
            }
            (existing, incoming)
        };
        let request = format!(
            "FIELD\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            hex(&existing[0]),
            hex(&existing[1]),
            hex(&existing[2]),
            hex(&existing[3]),
            hex(&existing[4]),
            hex(&incoming[0]),
            hex(&incoming[1]),
            hex(&incoming[2]),
            hex(&incoming[3]),
            hex(&incoming[4]),
        );
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 3, "FIELD response shape: {response:?}");
        assert_eq!(response[0], "FIELD");
        let existing_binding = FieldBinding {
            namespace: existing[0].as_str(),
            coordinates: existing[1].as_str(),
            credential: existing[2].as_str(),
            fact_source: existing[3].as_str(),
            fact_digest: existing[4].as_str(),
        };
        let incoming_binding = FieldBinding {
            namespace: incoming[0].as_str(),
            coordinates: incoming[1].as_str(),
            credential: incoming[2].as_str(),
            fact_source: incoming[3].as_str(),
            fact_digest: incoming[4].as_str(),
        };
        let certificate = FieldBindingCertificate::new(&existing_binding, &incoming_binding);
        let valid = parse_bool(&response[1]);
        let conflict = parse_bool(&response[2]);
        assert_eq!(valid, certificate.valid(), "FIELD valid case {i}");
        assert_eq!(conflict, certificate.conflict(), "FIELD conflict case {i}");
        saw_valid |= valid;
        saw_invalid |= !valid;
        saw_conflict |= conflict;
        saw_no_conflict |= !conflict;
    }
    check_count(&oracle, before, FIELD_CASES, "FIELD");
    assert!(saw_valid && saw_invalid && saw_conflict && saw_no_conflict);

    // 2. Arbitrary Unicode/empty snapshot identity strings.
    let before = oracle.exchanges;
    let mut saw_identity_true = false;
    let mut saw_identity_false = false;
    for i in 0..IDENTITY_CASES {
        let (before_str, after_str) = if i < 64 {
            let before = CURATED_STRINGS[i % CURATED_STRINGS.len()].to_owned();
            let after = if i % 4 == 0 {
                before.clone()
            } else {
                CURATED_STRINGS[(i * 5 + 3) % CURATED_STRINGS.len()].to_owned()
            };
            (before, after)
        } else {
            let before = random_text(&mut rng);
            let after = if rng.bool() {
                before.clone()
            } else {
                random_text(&mut rng)
            };
            (before, after)
        };
        let request = format!("IDENTITY\t{}\t{}", hex(&before_str), hex(&after_str));
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "IDENTITY response shape: {response:?}");
        assert_eq!(response[0], "IDENTITY");
        let expected =
            SnapshotIdentityCertificate::new(before_str.clone(), after_str.clone()).is_valid();
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, expected, "IDENTITY case {i}");
        saw_identity_true |= valid;
        saw_identity_false |= !valid;
    }
    check_count(&oracle, before, IDENTITY_CASES, "IDENTITY");
    assert!(saw_identity_true && saw_identity_false);

    // 3. Full u64 MV five-tuples.
    let before = oracle.exchanges;
    let mut saw_mv_true = false;
    let mut saw_mv_false = false;
    for i in 0..MV_CASES {
        let (source, view, missing, extra, drifted) = if i < 64 {
            let index = i / 6;
            match i % 6 {
                0 => {
                    let value = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    (value, value, 0, 0, 0)
                }
                1 => {
                    let value = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    (value, value, 1, 0, 0)
                }
                2 => {
                    let value = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    (value, value, 0, u64::MAX, 0)
                }
                3 => {
                    let value = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    (value, value, 0, 0, 1)
                }
                4 => {
                    let source = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    let view = U64_BOUNDARY[(index + 1) % U64_BOUNDARY.len()];
                    (source, view, 0, 0, 0)
                }
                _ => {
                    let value = U64_BOUNDARY[index % U64_BOUNDARY.len()];
                    (
                        value,
                        U64_BOUNDARY[(index + 1) % U64_BOUNDARY.len()],
                        U64_BOUNDARY[(index + 2) % U64_BOUNDARY.len()],
                        U64_BOUNDARY[(index + 3) % U64_BOUNDARY.len()],
                        U64_BOUNDARY[(index + 4) % U64_BOUNDARY.len()],
                    )
                }
            }
        } else if i % 8 == 0 {
            let value = pick_u64(&mut rng);
            (value, value, 0, 0, 0)
        } else {
            (
                pick_u64(&mut rng),
                pick_u64(&mut rng),
                pick_u64(&mut rng),
                pick_u64(&mut rng),
                pick_u64(&mut rng),
            )
        };
        let request = format!("MV\t{source}\t{view}\t{missing}\t{extra}\t{drifted}");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "MV response shape: {response:?}");
        assert_eq!(response[0], "MV");
        let expected = MvRefreshCertificate::new(source, view, missing, extra, drifted).is_valid();
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, expected, "MV case {i}");
        saw_mv_true |= valid;
        saw_mv_false |= !valid;
    }
    check_count(&oracle, before, MV_CASES, "MV");
    assert!(saw_mv_true && saw_mv_false);

    // 4. Public SnapshotState.step single transitions.
    let before = oracle.exchanges;
    let states = snapshot_states();
    let single_steps = [
        SnapshotStep::Write(0),
        SnapshotStep::Write(u64::MAX),
        SnapshotStep::Acquire,
        SnapshotStep::Publish,
    ];
    for i in 0..STEP_CASES {
        let state = states[i % states.len()].clone();
        let step = single_steps[(i / states.len()) % single_steps.len()].clone();
        let mut fields = vec!["STEP".to_owned()];
        push_state_fields(&mut fields, &state);
        fields.push(step_code(&step));
        let request = fields.join("\t");
        let response = oracle.request_fields(&request);
        let expected = state.step(&step);
        let actual = parse_state_response("STEP", &response);
        assert_eq!(actual, expected, "STEP case {i}");
        saw_some |= actual.is_some();
        saw_none |= actual.is_none();
    }
    check_count(&oracle, before, STEP_CASES, "STEP");

    // 5. Public SnapshotState.run trajectories at declared lengths.
    let before = oracle.exchanges;
    let mut saw_snap_true = false;
    let mut saw_snap_false = false;
    for &len in &SNAP_LENGTHS {
        let length_before = oracle.exchanges;
        for case in 0..SNAP_CASES_PER_LENGTH {
            let initial = if case < 8 {
                states[case % states.len()].clone()
            } else {
                random_snapshot_state(&mut rng)
            };
            let steps = if case < 8 {
                curated_pattern(case, len)
            } else {
                random_steps(&mut rng, len)
            };
            assert_eq!(steps.len(), len);
            let mut fields = vec!["SNAP".to_owned()];
            push_state_fields(&mut fields, &initial);
            fields.push(len.to_string());
            for step in &steps {
                fields.push(step_code(step));
            }
            let request = fields.join("\t");
            let response = oracle.request_fields(&request);
            let expected = initial.run(&steps);
            let actual = parse_state_response("SNAP", &response);
            assert_eq!(actual, expected, "SNAP length {len} case {case}");
            saw_snap_true |= actual.is_some();
            saw_snap_false |= actual.is_none();
        }
        check_count(
            &oracle,
            length_before,
            SNAP_CASES_PER_LENGTH,
            &format!("SNAP length {len}"),
        );
    }
    check_count(&oracle, before, SNAP_CASES, "SNAP");
    assert!(saw_snap_true && saw_snap_false);
    assert!(saw_some && saw_none);

    // 6. Public SnapshotExecution.valid certificates.
    let before = oracle.exchanges;
    let exec_patterns = [
        Vec::new(),
        vec![SnapshotStep::Write(5)],
        vec![SnapshotStep::Acquire, SnapshotStep::Publish],
        vec![
            SnapshotStep::Acquire,
            SnapshotStep::Acquire,
            SnapshotStep::Publish,
        ],
    ];
    let mut saw_exec_true = false;
    let mut saw_exec_false = false;
    for i in 0..SNAPEXEC_CASES {
        let initial = states[i % states.len()].clone();
        let steps = exec_patterns[(i / states.len()) % exec_patterns.len()].clone();
        let actual = initial.run(&steps);
        let final_state = if i % 2 == 0 {
            actual.clone().unwrap_or_else(|| states[7].clone())
        } else {
            match actual.clone() {
                Some(mut state) => {
                    state.mv = state.mv.wrapping_add(1);
                    state
                }
                None => states[7].clone(),
            }
        };
        let certificate =
            SnapshotExecutionCertificate::new(initial.clone(), steps.clone(), final_state.clone());
        let mut fields = vec!["SNAPEXEC".to_owned()];
        push_state_fields(&mut fields, &initial);
        push_state_fields(&mut fields, &final_state);
        fields.push(steps.len().to_string());
        for step in &steps {
            fields.push(step_code(step));
        }
        let request = fields.join("\t");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "SNAPEXEC response shape: {response:?}");
        assert_eq!(response[0], "SNAPEXEC");
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "SNAPEXEC case {i}");
        saw_exec_true |= valid;
        saw_exec_false |= !valid;
    }
    check_count(&oracle, before, SNAPEXEC_CASES, "SNAPEXEC");
    assert!(saw_exec_true && saw_exec_false);

    // 6b. Observed refresh lifecycle certificates (finite curated + adversarial cases).
    let before = oracle.exchanges;
    let mut obsref_cases: Vec<(LockKind, String, String, Vec<ObservedRefreshEvent>)> = Vec::new();
    let push_case =
        |lane: LockKind,
         snapshot: &str,
         events: Vec<ObservedRefreshEvent>,
         cases: &mut Vec<(LockKind, String, String, Vec<ObservedRefreshEvent>)>| {
            cases.push((lane, snapshot.to_owned(), snapshot.to_owned(), events));
        };
    for lane in [LockKind::Plan, LockKind::Title] {
        let cycle = |result: UnlockResult| {
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock { lane, result },
            ]
        };
        for result in [
            UnlockResult::Ok,
            UnlockResult::ReturnedFalse,
            UnlockResult::Error,
        ] {
            let mut events = cycle(result);
            push_case(lane, "snapshot-a", events.clone(), &mut obsref_cases);
            events.push(ObservedRefreshEvent::Close);
            push_case(lane, "snapshot-a", events, &mut obsref_cases);
        }
        let mut bootstrap = vec![
            ObservedRefreshEvent::Lock(lane),
            ObservedRefreshEvent::BeginTx(lane),
            ObservedRefreshEvent::Refresh,
            ObservedRefreshEvent::Refresh,
            ObservedRefreshEvent::Commit,
            ObservedRefreshEvent::Unlock {
                lane,
                result: UnlockResult::Ok,
            },
        ];
        push_case(lane, "snapshot-a", bootstrap.clone(), &mut obsref_cases);
        bootstrap.push(ObservedRefreshEvent::Close);
        push_case(lane, "snapshot-a", bootstrap, &mut obsref_cases);

        for events in [
            vec![],
            vec![ObservedRefreshEvent::Lock(lane)],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::Ok,
                },
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::Ok,
                },
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::Ok,
                },
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::ReturnedFalse,
                },
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::Error,
                },
            ],
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Close,
            ],
        ] {
            push_case(lane, "snapshot-a", events, &mut obsref_cases);
        }
    }
    for (before_snapshot, after_snapshot) in [
        ("", "snapshot-a"),
        ("snapshot-a", ""),
        ("snapshot-a", "snapshot-b"),
        ("", ""),
    ] {
        obsref_cases.push((
            LockKind::Plan,
            before_snapshot.to_owned(),
            after_snapshot.to_owned(),
            vec![
                ObservedRefreshEvent::Lock(LockKind::Plan),
                ObservedRefreshEvent::BeginTx(LockKind::Plan),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane: LockKind::Plan,
                    result: UnlockResult::Ok,
                },
            ],
        ));
    }
    let mut obsref_rng = SplitMix64::new(0x0B5E_EF00_2026);
    while obsref_cases.len() < OBSREF_CASES {
        let lane = if obsref_rng.bool() {
            LockKind::Plan
        } else {
            LockKind::Title
        };
        let snapshot_before = CURATED_STRINGS[obsref_rng.below(CURATED_STRINGS.len())].to_owned();
        let snapshot_after = if obsref_rng.below(4) == 0 {
            CURATED_STRINGS[obsref_rng.below(CURATED_STRINGS.len())].to_owned()
        } else {
            snapshot_before.clone()
        };
        let length = obsref_rng.below(9);
        let mut events = Vec::with_capacity(length);
        for _ in 0..length {
            let event = match obsref_rng.below(9) {
                0 => ObservedRefreshEvent::Lock(LockKind::Plan),
                1 => ObservedRefreshEvent::Lock(LockKind::Title),
                2 => ObservedRefreshEvent::BeginTx(LockKind::Plan),
                3 => ObservedRefreshEvent::BeginTx(LockKind::Title),
                4 => ObservedRefreshEvent::Refresh,
                5 => ObservedRefreshEvent::Commit,
                6 => ObservedRefreshEvent::Unlock {
                    lane: LockKind::Plan,
                    result: UnlockResult::Ok,
                },
                7 => ObservedRefreshEvent::Unlock {
                    lane: LockKind::Title,
                    result: UnlockResult::ReturnedFalse,
                },
                _ => ObservedRefreshEvent::Close,
            };
            events.push(event);
        }
        obsref_cases.push((lane, snapshot_before, snapshot_after, events));
    }
    let mut saw_obsref_true = false;
    let mut saw_obsref_false = false;
    for (index, (lane, snapshot_before, snapshot_after, events)) in obsref_cases.iter().enumerate()
    {
        let certificate = ObservedRefreshCertificate::new(
            *lane,
            SnapshotIdentityCertificate::new(snapshot_before.clone(), snapshot_after.clone()),
            events.clone(),
        );
        let mut fields = vec![
            "OBSREF".to_owned(),
            obsref_lane_code(*lane).to_owned(),
            hex(snapshot_before),
            hex(snapshot_after),
            events.len().to_string(),
        ];
        for event in events {
            fields.push(obsref_event_code(event));
        }
        let request = fields.join("\t");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "OBSREF response shape: {response:?}");
        assert_eq!(response[0], "OBSREF");
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "OBSREF case {index}");
        saw_obsref_true |= valid;
        saw_obsref_false |= !valid;
    }
    check_count(&oracle, before, OBSREF_CASES, "OBSREF");
    assert!(saw_obsref_true && saw_obsref_false);

    // 7. i64 intersection integer certificates.
    let before = oracle.exchanges;
    let mut saw_balance_true = false;
    let mut saw_balance_false = false;
    for i in 0..BALANCE_CASES {
        let (before_balance, income, outgo, after) = if i < 64 {
            if i % 4 == 0 {
                let before_balance = i as i64 * 3 - 40;
                let income = i as i64 % 11 - 5;
                let outgo = i as i64 % 7 - 3;
                (
                    before_balance,
                    income,
                    outgo,
                    before_balance + income - outgo,
                )
            } else {
                let before_balance = I64_BOUNDARY[i % I64_BOUNDARY.len()];
                let income = I64_BOUNDARY[(i * 3 + 1) % I64_BOUNDARY.len()];
                let outgo = I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()];
                let after = if i % 4 == 1 {
                    checked_i64(i128::from(before_balance) + i128::from(income) - i128::from(outgo))
                        .unwrap_or(I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()])
                } else {
                    I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()]
                };
                (before_balance, income, outgo, after)
            }
        } else if i % 4 == 0 {
            let before_balance = pick_i64(&mut rng);
            let income = pick_i64(&mut rng);
            let outgo = pick_i64(&mut rng);
            let after =
                checked_i64(i128::from(before_balance) + i128::from(income) - i128::from(outgo))
                    .unwrap_or_else(|| pick_i64(&mut rng));
            (before_balance, income, outgo, after)
        } else {
            (
                pick_i64(&mut rng),
                pick_i64(&mut rng),
                pick_i64(&mut rng),
                pick_i64(&mut rng),
            )
        };
        let request = format!("BALANCE\t{before_balance}\t{income}\t{outgo}\t{after}");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "BALANCE response shape: {response:?}");
        assert_eq!(response[0], "BALANCE");
        let certificate = BalanceTransition {
            before: decimal_i64(before_balance),
            income: decimal_i64(income),
            outgo: decimal_i64(outgo),
            after: decimal_i64(after),
        };
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "BALANCE case {i}");
        saw_balance_true |= valid;
        saw_balance_false |= !valid;
    }
    check_count(&oracle, before, BALANCE_CASES, "BALANCE");
    assert!(saw_balance_true && saw_balance_false);

    let before = oracle.exchanges;
    let mut saw_transfer_true = false;
    let mut saw_transfer_false = false;
    for i in 0..TRANSFER_CASES {
        let (source_before, source_after, dest_before, dest_after, income, outgo) = if i < 64 {
            if i % 4 == 0 {
                let source_before = i as i64 * 2 - 30;
                let dest_before = i as i64 * 5 - 70;
                let income = i as i64 % 9 - 4;
                let outgo = income;
                (
                    source_before,
                    source_before - outgo,
                    dest_before,
                    dest_before + income,
                    income,
                    outgo,
                )
            } else {
                let source_before = I64_BOUNDARY[i % I64_BOUNDARY.len()];
                let dest_before = I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()];
                let income = I64_BOUNDARY[(i * 3 + 1) % I64_BOUNDARY.len()];
                match i % 4 {
                    1 => {
                        let outgo = if income == i64::MAX {
                            i64::MIN
                        } else {
                            income + 1
                        };
                        let source_after =
                            checked_i64(i128::from(source_before) - i128::from(outgo))
                                .unwrap_or(I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()]);
                        let dest_after = checked_i64(i128::from(dest_before) + i128::from(income))
                            .unwrap_or(I64_BOUNDARY[(i * 11 + 4) % I64_BOUNDARY.len()]);
                        (
                            source_before,
                            source_after,
                            dest_before,
                            dest_after,
                            income,
                            outgo,
                        )
                    }
                    2 => {
                        let outgo = income;
                        let source_after =
                            checked_i64(i128::from(source_before) - i128::from(outgo))
                                .map(|value| value.wrapping_add(1))
                                .unwrap_or(I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()]);
                        let dest_after = checked_i64(i128::from(dest_before) + i128::from(income))
                            .unwrap_or(I64_BOUNDARY[(i * 11 + 4) % I64_BOUNDARY.len()]);
                        (
                            source_before,
                            source_after,
                            dest_before,
                            dest_after,
                            income,
                            outgo,
                        )
                    }
                    _ => {
                        let outgo = income;
                        let source_after =
                            checked_i64(i128::from(source_before) - i128::from(outgo))
                                .unwrap_or(I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()]);
                        let dest_after = checked_i64(i128::from(dest_before) + i128::from(income))
                            .map(|value| value.wrapping_add(1))
                            .unwrap_or(I64_BOUNDARY[(i * 11 + 4) % I64_BOUNDARY.len()]);
                        (
                            source_before,
                            source_after,
                            dest_before,
                            dest_after,
                            income,
                            outgo,
                        )
                    }
                }
            }
        } else {
            let source_before = pick_i64(&mut rng);
            let dest_before = pick_i64(&mut rng);
            let income = pick_i64(&mut rng);
            let outgo = if i % 4 == 0 {
                income
            } else {
                pick_i64(&mut rng)
            };
            let exact_source = checked_i64(i128::from(source_before) - i128::from(outgo));
            let exact_dest = checked_i64(i128::from(dest_before) + i128::from(income));
            let source_after = if i % 4 == 1 {
                exact_source
                    .map(|value| value.wrapping_add(1))
                    .unwrap_or_else(|| pick_i64(&mut rng))
            } else {
                exact_source.unwrap_or_else(|| pick_i64(&mut rng))
            };
            let dest_after = if i % 4 == 2 {
                exact_dest
                    .map(|value| value.wrapping_add(1))
                    .unwrap_or_else(|| pick_i64(&mut rng))
            } else {
                exact_dest.unwrap_or_else(|| pick_i64(&mut rng))
            };
            (
                source_before,
                source_after,
                dest_before,
                dest_after,
                income,
                outgo,
            )
        };
        let request = format!(
            "TRANSFER\t{source_before}\t{source_after}\t{dest_before}\t{dest_after}\t{income}\t{outgo}"
        );
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "TRANSFER response shape: {response:?}");
        assert_eq!(response[0], "TRANSFER");
        let certificate = TransferCertificate {
            source_before: decimal_i64(source_before),
            source_after: decimal_i64(source_after),
            dest_before: decimal_i64(dest_before),
            dest_after: decimal_i64(dest_after),
            income: decimal_i64(income),
            outgo: decimal_i64(outgo),
        };
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "TRANSFER case {i}");
        saw_transfer_true |= valid;
        saw_transfer_false |= !valid;
    }
    check_count(&oracle, before, TRANSFER_CASES, "TRANSFER");
    assert!(saw_transfer_true && saw_transfer_false);

    let before = oracle.exchanges;
    let mut saw_measure_true = false;
    let mut saw_measure_false = false;
    for i in 0..MEASURE_CASES {
        let (before_measure, delta, after) = if i < 32 {
            if i % 2 == 0 {
                let before_measure = i as i64 * 2 - 30;
                let delta = i as i64 % 7 - 3;
                (before_measure, delta, before_measure + delta)
            } else {
                let before_measure = I64_BOUNDARY[i % I64_BOUNDARY.len()];
                let delta = I64_BOUNDARY[(i * 3 + 1) % I64_BOUNDARY.len()];
                let after = checked_i64(i128::from(before_measure) + i128::from(delta))
                    .unwrap_or(I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()]);
                (before_measure, delta, after)
            }
        } else {
            measure_triplet(&mut rng, i % 4 == 0)
        };
        let request = format!("MEASURE\t{before_measure}\t{delta}\t{after}");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "MEASURE response shape: {response:?}");
        assert_eq!(response[0], "MEASURE");
        let certificate = MeasureTransition::new(
            decimal_i64(before_measure),
            decimal_i64(delta),
            decimal_i64(after),
        );
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "MEASURE case {i}");
        saw_measure_true |= valid;
        saw_measure_false |= !valid;
    }
    check_count(&oracle, before, MEASURE_CASES, "MEASURE");
    assert!(saw_measure_true && saw_measure_false);

    let before = oracle.exchanges;
    let mut saw_multi_true = false;
    let mut saw_multi_false = false;
    for i in 0..MULTIMEASURE_CASES {
        let all_valid = i % 5 == 0;
        let mut transitions = [(0i64, 0i64, 0i64); 4];
        for (slot, transition) in transitions.iter_mut().enumerate() {
            *transition = if all_valid {
                measure_triplet(&mut rng, true)
            } else if i % 5 == 1 && slot == 3 {
                let (before_value, delta, after) = measure_triplet(&mut rng, true);
                (before_value, delta, after.wrapping_add(1))
            } else {
                measure_triplet(&mut rng, i % 5 == 2 && slot % 2 == 0)
            };
        }
        let request = format!(
            "MULTIMEASURE\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            transitions[0].0,
            transitions[0].1,
            transitions[0].2,
            transitions[1].0,
            transitions[1].1,
            transitions[1].2,
            transitions[2].0,
            transitions[2].1,
            transitions[2].2,
            transitions[3].0,
            transitions[3].1,
            transitions[3].2,
        );
        let response = oracle.request_fields(&request);
        assert_eq!(
            response.len(),
            2,
            "MULTIMEASURE response shape: {response:?}"
        );
        assert_eq!(response[0], "MULTIMEASURE");
        let make = |triplet: (i64, i64, i64)| {
            MeasureTransition::new(
                decimal_i64(triplet.0),
                decimal_i64(triplet.1),
                decimal_i64(triplet.2),
            )
        };
        let certificate = MultiMeasureCertificate {
            qty: make(transitions[0]),
            weight: make(transitions[1]),
            volume: make(transitions[2]),
            amount: make(transitions[3]),
        };
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "MULTIMEASURE case {i}");
        saw_multi_true |= valid;
        saw_multi_false |= !valid;
    }
    check_count(&oracle, before, MULTIMEASURE_CASES, "MULTIMEASURE");
    assert!(saw_multi_true && saw_multi_false);

    let before = oracle.exchanges;
    let mut saw_rollup_true = false;
    let mut saw_rollup_false = false;
    for i in 0..ROLLUP_CASES {
        let count = if i < 64 {
            [0usize, 1, 2, 3, 4, 7][i % 6]
        } else {
            [0usize, 1, 2, 3, 5, 8, 16, 32][rng.below(8)]
        };
        let valid_case = i % 5 == 0;
        let direct = if valid_case {
            i as i64 % 50 - 25
        } else {
            pick_i64(&mut rng)
        };
        let children: Vec<i64> = (0..count)
            .map(|_| {
                if valid_case {
                    (rng.next_u64() % 101) as i64 - 50
                } else {
                    pick_i64(&mut rng)
                }
            })
            .collect();
        let sum = children
            .iter()
            .fold(i128::from(direct), |acc, child| acc + i128::from(*child));
        let (incremental, descendants_valid) = if valid_case {
            (checked_i64(sum).expect("small valid rollup fits i64"), true)
        } else {
            match i % 5 {
                1 => {
                    let tampered = checked_i64(sum)
                        .map(|value| value.wrapping_add(1))
                        .unwrap_or_else(|| pick_i64(&mut rng));
                    (tampered, true)
                }
                2 => (
                    checked_i64(sum).unwrap_or_else(|| pick_i64(&mut rng)),
                    false,
                ),
                3 => (
                    checked_i64(sum + 1).unwrap_or_else(|| pick_i64(&mut rng)),
                    true,
                ),
                _ => (pick_i64(&mut rng), rng.bool()),
            }
        };
        let mut fields = vec![
            "ROLLUP".to_owned(),
            incremental.to_string(),
            direct.to_string(),
            bool_lit(descendants_valid).to_owned(),
            children.len().to_string(),
        ];
        fields.extend(children.iter().map(ToString::to_string));
        let request = fields.join("\t");
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "ROLLUP response shape: {response:?}");
        assert_eq!(response[0], "ROLLUP");
        let certificate = RollupCertificate::new(
            decimal_i64(incremental),
            decimal_i64(direct),
            children.iter().copied().map(decimal_i64).collect(),
            descendants_valid,
        );
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "ROLLUP case {i}");
        saw_rollup_true |= valid;
        saw_rollup_false |= !valid;
    }
    check_count(&oracle, before, ROLLUP_CASES, "ROLLUP");
    assert!(saw_rollup_true && saw_rollup_false);

    let before = oracle.exchanges;
    let mut saw_stocktake_true = false;
    let mut saw_stocktake_false = false;
    for i in 0..STOCKTAKE_CASES {
        let (book, counted, projected_counted, projected_variance) = if i % 4 == 0 {
            let book = i as i64 * 2 - 80;
            let counted = i as i64 * 3 - 50;
            let delta = counted - book;
            (book, counted, Some(counted), Some(delta))
        } else if i < 64 {
            let book = I64_BOUNDARY[i % I64_BOUNDARY.len()];
            let counted = I64_BOUNDARY[(i * 3 + 1) % I64_BOUNDARY.len()];
            let delta = checked_i64(i128::from(counted) - i128::from(book));
            match i % 4 {
                1 => {
                    let variance = delta
                        .map(|value| value.wrapping_add(1))
                        .unwrap_or(I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()]);
                    (book, counted, Some(counted), Some(variance))
                }
                2 => (book, counted, None, delta),
                _ => (
                    book,
                    counted,
                    Some(counted),
                    Some(I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()]),
                ),
            }
        } else {
            let book = pick_i64(&mut rng);
            let counted = pick_i64(&mut rng);
            match i % 4 {
                1 => (book, counted, Some(counted), Some(pick_i64(&mut rng))),
                2 => (book, counted, None, Some(pick_i64(&mut rng))),
                _ => (
                    book,
                    counted,
                    if rng.bool() { Some(counted) } else { None },
                    if rng.bool() {
                        Some(pick_i64(&mut rng))
                    } else {
                        None
                    },
                ),
            }
        };
        let request = format!(
            "STOCKTAKE\t{book}\t{counted}\t{}\t{}",
            projected_counted.map_or_else(|| "-".to_owned(), |value| value.to_string()),
            projected_variance.map_or_else(|| "-".to_owned(), |value| value.to_string()),
        );
        let response = oracle.request_fields(&request);
        assert_eq!(response.len(), 2, "STOCKTAKE response shape: {response:?}");
        assert_eq!(response[0], "STOCKTAKE");
        let certificate = StocktakeCertificate::new(
            decimal_i64(book),
            decimal_i64(counted),
            projected_counted.map(decimal_i64),
            projected_variance.map(decimal_i64),
        );
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "STOCKTAKE case {i}");
        saw_stocktake_true |= valid;
        saw_stocktake_false |= !valid;
    }
    check_count(&oracle, before, STOCKTAKE_CASES, "STOCKTAKE");
    assert!(saw_stocktake_true && saw_stocktake_false);

    let before = oracle.exchanges;
    let mut saw_calibration_true = false;
    let mut saw_calibration_false = false;
    for i in 0..CALIBRATION_CASES {
        let (book_before, counted, voucher_delta, book_after) = if i % 4 == 0 {
            let book_before = i as i64 * 2 - 80;
            let counted = i as i64 * 3 - 50;
            let voucher_delta = counted - book_before;
            (book_before, counted, voucher_delta, counted)
        } else if i < 64 {
            let book_before = I64_BOUNDARY[i % I64_BOUNDARY.len()];
            let counted = I64_BOUNDARY[(i * 3 + 1) % I64_BOUNDARY.len()];
            let delta = checked_i64(i128::from(counted) - i128::from(book_before));
            match i % 4 {
                1 => {
                    let voucher_delta =
                        delta.unwrap_or(I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()]);
                    (book_before, counted, voucher_delta, counted.wrapping_add(1))
                }
                2 => {
                    let voucher_delta = delta
                        .map(|value| value.wrapping_add(1))
                        .unwrap_or(I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()]);
                    (book_before, counted, voucher_delta, counted)
                }
                _ => (
                    book_before,
                    counted,
                    I64_BOUNDARY[(i * 7 + 3) % I64_BOUNDARY.len()],
                    I64_BOUNDARY[(i * 5 + 2) % I64_BOUNDARY.len()],
                ),
            }
        } else {
            let book_before = pick_i64(&mut rng);
            let counted = pick_i64(&mut rng);
            match i % 4 {
                1 => {
                    let voucher_delta = pick_i64(&mut rng);
                    let book_after = if rng.bool() {
                        counted
                    } else {
                        pick_i64(&mut rng)
                    };
                    (book_before, counted, voucher_delta, book_after)
                }
                2 => (book_before, counted, pick_i64(&mut rng), counted),
                _ => (book_before, counted, pick_i64(&mut rng), pick_i64(&mut rng)),
            }
        };
        let request =
            format!("CALIBRATION\t{book_before}\t{counted}\t{voucher_delta}\t{book_after}");
        let response = oracle.request_fields(&request);
        assert_eq!(
            response.len(),
            2,
            "CALIBRATION response shape: {response:?}"
        );
        assert_eq!(response[0], "CALIBRATION");
        let certificate = StocktakeCalibrationCertificate::new(
            decimal_i64(book_before),
            decimal_i64(counted),
            decimal_i64(voucher_delta),
            decimal_i64(book_after),
        );
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "CALIBRATION case {i}");
        saw_calibration_true |= valid;
        saw_calibration_false |= !valid;
    }
    check_count(&oracle, before, CALIBRATION_CASES, "CALIBRATION");
    assert!(saw_calibration_true && saw_calibration_false);

    // 14. UNITCONVERSION exact/unit-direction/window/metadata certificates.
    let unit_values = [
        d("0"),
        d("1"),
        d("2"),
        d("3"),
        d("5"),
        d("25"),
        d("2.5"),
        d("0.3"),
        d("0.1"),
        d("1.23"),
    ];
    let unit_rates = [
        (1i64, 1i64),
        (0, 1),
        (1, 0),
        (-1, 1),
        (1000, 1),
        (1, 3),
        (1, 2),
        (3, 10),
        (10, 3),
        (2, 5),
    ];
    let before = oracle.exchanges;
    let mut saw_uc_true = false;
    let mut saw_uc_false = false;
    for i in 0..UNITCONVERSION_CASES {
        let value = unit_values[i % unit_values.len()];
        let (rate_num, rate_den) = unit_rates[(i / unit_values.len()) % unit_rates.len()];
        let source_dim = if i % 17 == 0 { "volume" } else { "mass" };
        let target_dim = if i % 23 == 0 { "volume" } else { "mass" };
        let input_source_unit = if i % 11 == 0 { "g-test" } else { "kg-test" };
        let input_target_unit = if i % 11 == 0 { "kg-test" } else { "g-test" };
        let out_source_unit = if i % 13 == 0 { "g-test" } else { "kg-test" };
        let out_target_unit = if i % 13 == 0 { "kg-test" } else { "g-test" };
        let authority = if i % 29 == 0 { "" } else { "test-authority" };
        let provenance = if i % 31 == 0 { "" } else { "test-provenance" };
        let version = if i % 37 == 0 { "" } else { "test-v1" };
        let effective_from = if i % 19 == 0 { 200u64 } else { 100 };
        let effective_until = if i % 41 == 0 { 100u64 } else { 200 };
        let at_time = match i % 7 {
            0 => 99,
            1 => 200,
            _ => 150,
        };
        let policy = UnitConversionPolicy {
            source_dimension: source_dim.to_string(),
            target_dimension: target_dim.to_string(),
            source_unit: "kg-test".to_string(),
            target_unit: "g-test".to_string(),
            rate_num: Decimal::from(rate_num),
            rate_den: Decimal::from(rate_den),
            authority: authority.to_string(),
            provenance: provenance.to_string(),
            version: version.to_string(),
            effective_from,
            effective_until,
        };
        let input = UnitConversionInput {
            dimension: source_dim.to_string(),
            source_unit: input_source_unit.to_string(),
            target_unit: input_target_unit.to_string(),
            value,
            at_time,
        };
        let exact = try_exact_unit_conversion(&policy, &input);
        let target = match i % 3 {
            0 => exact.unwrap_or(d("0")),
            1 => exact.unwrap_or(d("0")),
            _ => exact.map_or_else(|| d("0"), |value| value + d("0.0001")),
        };
        let certificate = UnitConversionCertificate {
            policy,
            input,
            source_unit: out_source_unit.to_string(),
            target_unit: out_target_unit.to_string(),
            target_value: target,
        };
        let mut fields = vec![
            "UNITCONVERSION".to_owned(),
            source_dim.to_owned(),
            target_dim.to_owned(),
            "kg-test".to_owned(),
            "g-test".to_owned(),
            rate_num.to_string(),
            rate_den.to_string(),
            authority.to_owned(),
            provenance.to_owned(),
            version.to_owned(),
            effective_from.to_string(),
            effective_until.to_string(),
            source_dim.to_owned(),
            input_source_unit.to_owned(),
            input_target_unit.to_owned(),
        ];
        push_decimal_parts(&mut fields, value);
        fields.push(at_time.to_string());
        fields.push(out_source_unit.to_owned());
        fields.push(out_target_unit.to_owned());
        push_decimal_parts(&mut fields, target);
        let request = fields.join("\t");
        let response = oracle.request_fields(&request);
        assert_eq!(
            response.len(),
            2,
            "UNITCONVERSION response shape: {response:?}"
        );
        assert_eq!(response[0], "UNITCONVERSION");
        let valid = parse_bool(&response[1]);
        assert_eq!(valid, certificate.is_valid(), "UNITCONVERSION case {i}");
        saw_uc_true |= valid;
        saw_uc_false |= !valid;
    }
    check_count(&oracle, before, UNITCONVERSION_CASES, "UNITCONVERSION");
    assert!(saw_uc_true && saw_uc_false);

    // 15. UNITQUANTIZE explicit scale/rounding metadata and results.
    let quant_values = [
        d("0"),
        d("1"),
        d("2.5"),
        d("-2.5"),
        d("0.125"),
        d("1.2345"),
        d("199"),
        d("-199"),
        d("8"),
    ];
    let quant_modes = [RoundingMode::HalfEven, RoundingMode::TowardZero];
    let quant_targets = [0u32, 1, 2, 4, 28, 29];
    let before = oracle.exchanges;
    let mut saw_uq_some = false;
    let mut saw_uq_none = false;
    for i in 0..UNITQUANTIZE_CASES {
        let value = quant_values[i % quant_values.len()];
        let mode = quant_modes[(i / quant_values.len()) % quant_modes.len()];
        let target_scale =
            quant_targets[(i / (quant_values.len() * quant_modes.len())) % quant_targets.len()];
        let expected = quantize_unit_value(value, target_scale, mode);
        let request = format!(
            "UNITQUANTIZE\t{}\t{}\t{}\t{}",
            value.mantissa(),
            value.scale(),
            rounding_code(mode),
            target_scale
        );
        let response = oracle.request_fields(&request);
        assert_eq!(response[0], "UNITQUANTIZE");
        match expected {
            None => {
                assert_eq!(response, vec!["UNITQUANTIZE", "none"], "case {i}");
                saw_uq_none = true;
            }
            Some(quantized) => {
                assert_eq!(response.len(), 3, "UNITQUANTIZE shape: {response:?}");
                assert_eq!(
                    response[1],
                    quantized.value.mantissa().to_string(),
                    "UNITQUANTIZE mantissa case {i}"
                );
                assert_eq!(response[2], quantized.scale.to_string(), "scale case {i}");
                assert!(quantized.scale_metadata_matches());
                saw_uq_some = true;
            }
        }
    }
    check_count(&oracle, before, UNITQUANTIZE_CASES, "UNITQUANTIZE");
    assert!(saw_uq_some && saw_uq_none);

    assert_eq!(oracle.exchanges, TOTAL_CASES, "total declared case count");
    assert!(
        oracle.exchange("BOGUS\tline").starts_with("ERR\t"),
        "oracle should reject malformed lines without exiting"
    );
    oracle.finish();
}
