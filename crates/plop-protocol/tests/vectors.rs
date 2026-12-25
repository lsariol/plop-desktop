//! The vectors every implementation of Plop's protocol shares, and RFC 9180's own for HPKE.

use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR};
use plop_protocol::{
    Attempt, Bytes, ContentKey, FileDigest, Fixed, Id, Identity, KeyStatement, Manifest, Nonce,
    Outcome, PairingLink, PairingSecret, Route, Sealer, Signature, Statement, Trailer,
    comparison_code, comparison_commitment, decode_piece, open_key, piece_hash, prove_registration,
    sha256, sign_answer, sign_offer, sign_receipt, sign_transfer, trust, verify_answer,
    verify_offer, verify_receipt, verify_registration, verify_transfer,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/v1.json")).unwrap()
}

fn get<T: DeserializeOwned>(value: &Value, field: &str) -> T {
    serde_json::from_value(value[field].clone()).unwrap_or_else(|e| panic!("{field}: {e}"))
}

fn identity(vectors: &Value, name: &str) -> Identity {
    let device = vectors["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == name)
        .unwrap();
    let seed: Fixed<32> = get(device, "sign_seed");
    let encryption: Fixed<32> = get(device, "enc_priv");
    let key_no = device["statement"]["key_no"].as_u64().unwrap();
    Identity::from_secrets(&seed.0, &encryption.0, key_no).unwrap()
}

#[test]
fn devices() {
    let vectors = vectors();
    for device in vectors["devices"].as_array().unwrap() {
        let account: Id = get(device, "account_id");
        let identity = identity(&vectors, device["name"].as_str().unwrap());
        assert_eq!(identity.device_id(), get(device, "device_id"));
        let statement: KeyStatement = get(device, "statement");
        assert_eq!(identity.statement(&account), statement);
        assert_eq!(statement.verify(&account, &identity.device_id()), Ok(()));

        let challenge: Bytes = get(device, "challenge");
        let proof: Signature = get(device, "proof");
        assert_eq!(prove_registration(&identity, &account, &challenge.0), proof);
        assert_eq!(
            verify_registration(&account, &challenge.0, &statement, &proof),
            Ok(())
        );
    }
}

#[test]
fn trusted_devices() {
    for case in vectors()["trust"].as_array().unwrap() {
        let statements: Vec<Statement> = get(case, "statements");
        let found = trust(&get(case, "account_id"), get(case, "me"), &statements).trusted;
        let want: Vec<Id> = get(case, "trusted");
        assert_eq!(found, want.into_iter().collect(), "{}", case["name"]);
    }
}

#[test]
fn pairing_by_qr_code() {
    let vectors = vectors();
    let case = &vectors["pairing_qr"];
    let link = PairingLink {
        origin: "https://plop.example".into(),
        pairing: get(case, "pairing_id"),
        secret: PairingSecret(get::<Fixed<16>>(case, "secret").0),
        device: get(case, "a"),
    };
    let text = case["link"].as_str().unwrap();
    assert_eq!(*link.reveal(), text);
    assert_eq!(PairingLink::parse(text), Ok(link.clone()));
    let token: Fixed<32> = get(case, "join_token");
    assert_eq!(*link.secret.join_token(&link.pairing), token.0);
    let (account, b) = (get(case, "account_id"), get(case, "b"));
    let mac = link.secret.mac(&account, &link.pairing, &link.device, &b);
    assert_eq!(mac, get(case, "mac"));
}

#[test]
fn pairing_by_number() {
    let vectors = vectors();
    let case = &vectors["sas"];
    let (account, a, b) = (get(case, "account_id"), get(case, "a"), get(case, "b"));
    let (nonce_a, nonce_b): (Nonce, Nonce) = (get(case, "nonce_a"), get(case, "nonce_b"));
    assert_eq!(
        comparison_commitment(&account, &a, &b, &nonce_a),
        get(case, "commitment")
    );
    assert_eq!(
        comparison_code(&account, &a, &b, &nonce_a, &nonce_b),
        get::<String>(case, "code")
    );
}

#[test]
fn a_whole_transfer() {
    let vectors = vectors();
    let case = &vectors["transfer"];
    let sender = identity(&vectors, case["sender"].as_str().unwrap());
    let destination = identity(&vectors, case["destination"].as_str().unwrap());
    let route = Route {
        account: get(case, "account_id"),
        transfer: get(case, "transfer_id"),
        sender: sender.device_id(),
        destination: destination.device_id(),
        key_no: get(case, "key_no"),
    };
    let key_bytes = get::<Bytes>(case, "sealed_key").0;
    let manifest_bytes = get::<Bytes>(case, "sealed_manifest").0;

    let signature: Signature = get(case, "sender_sig");
    let signed = sign_transfer(&sender, &route, &key_bytes, &manifest_bytes);
    assert_eq!(signed, signature);
    let public = sender.sign_pub();
    let checked = verify_transfer(&route, &public, &key_bytes, &manifest_bytes, &signature);
    assert_eq!(checked, Ok(()));

    let key = open_key(&route, &destination, &key_bytes).unwrap();
    assert_eq!(key, ContentKey(get::<Fixed<32>>(case, "content_key").0));
    let sealer = Sealer::new(route.transfer, &key);
    let manifest = Manifest::open(&sealer, &manifest_bytes).unwrap();
    let plain: Manifest = serde_json::from_str(case["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(manifest, plain);

    let first_chunks = manifest.first_chunks();
    let chunks = case["chunks"].as_array().unwrap();
    assert_eq!(manifest.chunks(), chunks.len() as u64);
    let mut digests: Vec<_> = manifest
        .files
        .iter()
        .map(|f| FileDigest::new(f.size, manifest.chunk_size))
        .collect();
    for (number, chunk) in chunks.iter().enumerate() {
        let piece = manifest.piece(&first_chunks, number as u64).unwrap();
        assert_eq!(piece.place.file, get::<u64>(chunk, "file"));
        assert_eq!(piece.place.piece, get::<u64>(chunk, "piece"));
        assert_eq!(piece.place.last, get::<bool>(chunk, "last"));
        assert_eq!(piece.size, get::<u64>(chunk, "size"));

        let mut sealed = get::<Bytes>(chunk, "sealed").0;
        let coded = sealer.open_chunk(&piece.place, &mut sealed).unwrap();
        let data = decode_piece(coded, piece.size).unwrap();
        let fill = chunk["fill"].as_str().unwrap().bytes().cycle();
        assert!(data.iter().copied().eq(fill.take(data.len())));
        let hash = piece_hash(&data);
        assert_eq!(hash, get(chunk, "sha256"));
        digests[piece.place.file as usize].add(&hash);
    }

    let trailer_bytes = get::<Bytes>(case, "sealed_trailer").0;
    let trailer = Trailer::open(&sealer, &trailer_bytes, manifest.files.len()).unwrap();
    let plain: Trailer = serde_json::from_str(case["trailer"].as_str().unwrap()).unwrap();
    assert_eq!(trailer, plain);
    let digests: Vec<_> = digests.into_iter().map(FileDigest::finish).collect();
    assert_eq!(trailer.digests, digests);

    let receipt: Signature = get(case, "receipt");
    let hash = sha256(&manifest_bytes);
    let signed = sign_receipt(&destination, &route, &hash, Outcome::Delivered);
    assert_eq!(signed, receipt);
    let public = destination.sign_pub();
    let checked = verify_receipt(&route, &public, &hash, Outcome::Delivered, &receipt);
    assert_eq!(checked, Ok(()));
}

#[test]
fn direct_connections() {
    let vectors = vectors();
    let case: Value = serde_json::from_str(include_str!("vectors/direct.json")).unwrap();
    let sender = identity(&vectors, case["sender"].as_str().unwrap());
    let destination = identity(&vectors, case["destination"].as_str().unwrap());
    let attempt = Attempt {
        account: get(&case, "account_id"),
        transfer: get(&case, "transfer_id"),
        session: get(&case, "session"),
        sender: sender.device_id(),
        destination: destination.device_id(),
    };
    let (offer, answer): (String, String) = (get(&case, "offer_sdp"), get(&case, "answer_sdp"));

    let signature: Signature = get(&case, "offer_sig");
    assert_eq!(sign_offer(&sender, &attempt, &offer), signature);
    let checked = verify_offer(&attempt, &sender.sign_pub(), &offer, &signature);
    assert_eq!(checked, Ok(()));

    let signature: Signature = get(&case, "answer_sig");
    let signed = sign_answer(&destination, &attempt, &offer, &answer);
    assert_eq!(signed, signature);
    let public = destination.sign_pub();
    let checked = verify_answer(&attempt, &public, &offer, &answer, &signature);
    assert_eq!(checked, Ok(()));
}

/// The base-mode vector for DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, from the test
/// vectors published with RFC 9180 (mode 0, KEM 0x0020, KDF 0x0001, AEAD 0x0002).
#[test]
fn hpke_matches_rfc_9180() {
    type X25519 = X25519HkdfSha256;
    let case: Value = serde_json::from_str(include_str!("vectors/rfc9180.json")).unwrap();
    let hex = |value: &Value| -> Vec<u8> {
        let text = value.as_str().unwrap();
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    };
    let private = <X25519 as Kem>::PrivateKey::from_bytes(&hex(&case["skRm"])).unwrap();
    let public = <X25519 as Kem>::PublicKey::from_bytes(&hex(&case["pkRm"])).unwrap();
    assert!(X25519::sk_to_pk(&private) == public);
    let encapsulated = <X25519 as Kem>::EncappedKey::from_bytes(&hex(&case["enc"])).unwrap();
    let mut receiver = hpke::setup_receiver::<AesGcm256, HkdfSha256, X25519>(
        &OpModeR::Base,
        &private,
        &encapsulated,
        &hex(&case["info"]),
    )
    .unwrap();
    let messages = case["encryptions"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    for message in messages {
        let opened = receiver
            .open(&hex(&message["ct"]), &hex(&message["aad"]))
            .unwrap();
        assert_eq!(opened, hex(&message["pt"]));
    }
}
