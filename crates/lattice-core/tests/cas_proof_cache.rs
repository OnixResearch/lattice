use std::path::Path;

use lattice_core::CAS_ACTION_PROOF_SCHEMA;
use lattice_core::CasActionProofCache;
use lattice_core::CasActionProofInput;
use lattice_core::CasProofError;
use lattice_core::CasProofLookup;
use lattice_core::hash_bytes_hex;

const KILN2_CAS_DIR: &str = "/var/lib/kiln2/cas";

fn flip_one_hex_char(hex: &str) -> String {
    let mut chars: Vec<char> = hex.chars().collect();
    if let Some(first) = chars.first_mut() {
        *first = if *first == 'a' { 'b' } else { 'a' };
    }
    chars.into_iter().collect()
}

#[test]
fn identical_input_hits_and_uses_kiln2_compatible_filename() {
    let cache = CasActionProofCache::in_memory(KILN2_CAS_DIR);

    let input_a = hash_bytes_hex(b"source-file-alpha");
    let input_b = hash_bytes_hex(b"source-file-beta");
    let tool = hash_bytes_hex(b"rustc-1.88.0-binary");

    let write_input = CasActionProofInput {
        inputs_b3: vec![input_b.clone(), input_a.clone()],
        tool_binary_b3: tool.clone(),
    };
    let stored = cache.put(&write_input, 0, b"build ok\n").expect("persist action proof");

    assert_eq!(stored.schema, CAS_ACTION_PROOF_SCHEMA);
    let expected_file = Path::new(KILN2_CAS_DIR).join(format!("lattice-proof-{}.json", stored.input_b3));
    assert_eq!(cache.proof_path(&stored.input_b3).expect("proof path"), expected_file);
    assert!(
        cache.store().raw_bytes(&expected_file).expect("raw bytes").is_some(),
        "proof entry must exist at {}",
        expected_file.display()
    );

    // Lookup with identical inputs (even in opposite order) -> HIT.
    let read_input = CasActionProofInput {
        inputs_b3: vec![input_a, input_b],
        tool_binary_b3: tool,
    };
    let lookup = cache.lookup(&read_input).expect("lookup proof");
    assert_eq!(lookup, CasProofLookup::Hit(stored));
}

#[test]
fn one_byte_input_or_tool_mutation_misses() {
    let cache = CasActionProofCache::in_memory(KILN2_CAS_DIR);

    let mut source_bytes = b"fn main() { println!(\"hello\"); }".to_vec();
    let mut tool_bytes = b"cargo-binary-v1".to_vec();

    let original_input = CasActionProofInput {
        inputs_b3: vec![hash_bytes_hex(&source_bytes)],
        tool_binary_b3: hash_bytes_hex(&tool_bytes),
    };
    let stored = cache.put(&original_input, 0, b"compiled").expect("persist original proof");
    assert_eq!(cache.lookup(&original_input).expect("original lookup"), CasProofLookup::Hit(stored));

    // 1-byte mutation in input bytes -> MISS.
    source_bytes[0] ^= 0x01;
    let mutated_source_input = CasActionProofInput {
        inputs_b3: vec![hash_bytes_hex(&source_bytes)],
        tool_binary_b3: hash_bytes_hex(&tool_bytes),
    };
    assert_eq!(cache.lookup(&mutated_source_input).expect("mutated source lookup"), CasProofLookup::Miss);

    // Restore source, mutate 1 byte in tool binary -> MISS.
    source_bytes[0] ^= 0x01;
    tool_bytes[0] ^= 0x01;
    let mutated_tool_input = CasActionProofInput {
        inputs_b3: vec![hash_bytes_hex(&source_bytes)],
        tool_binary_b3: hash_bytes_hex(&tool_bytes),
    };
    assert_eq!(cache.lookup(&mutated_tool_input).expect("mutated tool lookup"), CasProofLookup::Miss);
}

#[test]
fn one_byte_proof_tamper_fails_closed_as_tampered() {
    let cache = CasActionProofCache::in_memory(KILN2_CAS_DIR);

    let input = CasActionProofInput {
        inputs_b3: vec![hash_bytes_hex(b"input-payload")],
        tool_binary_b3: hash_bytes_hex(b"tool-binary"),
    };
    let stored = cache.put(&input, 0, b"clean stdout").expect("persist clean proof");
    let proof_path = cache.proof_path(&stored.input_b3).expect("compute proof path");

    // 1-byte tamper in proof_digest -> Tampered.
    let mut tampered_digest = stored.clone();
    tampered_digest.proof_digest = flip_one_hex_char(&stored.proof_digest);
    cache
        .store()
        .overwrite_raw(&proof_path, serde_json::to_vec_pretty(&tampered_digest).expect("serialize tampered digest"))
        .expect("write tampered digest");
    assert!(matches!(cache.lookup(&input).expect("lookup tampered digest"), CasProofLookup::Tampered { .. }));

    // 1-byte tamper in stdout_b3 -> Tampered.
    let mut tampered_stdout = stored.clone();
    tampered_stdout.stdout_b3 = flip_one_hex_char(&stored.stdout_b3);
    cache
        .store()
        .overwrite_raw(&proof_path, serde_json::to_vec_pretty(&tampered_stdout).expect("serialize tampered stdout"))
        .expect("write tampered stdout");
    assert!(matches!(cache.lookup(&input).expect("lookup tampered stdout"), CasProofLookup::Tampered { .. }));

    // 1-byte tamper in exit_code (0 -> 1) -> Tampered.
    let mut tampered_exit = stored.clone();
    tampered_exit.exit_code = 1;
    cache
        .store()
        .overwrite_raw(&proof_path, serde_json::to_vec_pretty(&tampered_exit).expect("serialize tampered exit"))
        .expect("write tampered exit");
    assert!(matches!(cache.lookup(&input).expect("lookup tampered exit"), CasProofLookup::Tampered { .. }));

    // Raw 1-byte corruption in JSON bytes -> Tampered.
    let mut raw = serde_json::to_vec_pretty(&stored).expect("serialize clean proof");
    raw[0] = b'X';
    cache.store().overwrite_raw(&proof_path, raw).expect("write corrupt json");
    assert!(matches!(cache.lookup(&input).expect("lookup corrupt json"), CasProofLookup::Tampered { .. }));
}

#[test]
fn rejects_malformed_digests_fail_closed() {
    let cache = CasActionProofCache::in_memory(KILN2_CAS_DIR);
    let bad = CasActionProofInput {
        inputs_b3: vec!["not-a-blake3-hash".to_owned()],
        tool_binary_b3: hash_bytes_hex(b"tool"),
    };
    assert_eq!(cache.lookup(&bad), Err(CasProofError::InvalidDigest { field: "inputs_b3" }));
    assert_eq!(cache.proof_path("../escape"), Err(CasProofError::InvalidDigest { field: "input_b3" }));
}
