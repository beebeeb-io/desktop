//! Checks the build time a release build bakes in, and leaves it in the binary as a mark the release workflow reads.
//!
//! `BEEBEEB_BUILD_NOT_BEFORE` (unix seconds; the release workflow sets it to the commit's time) becomes
//! `host::BUILD_NOT_BEFORE`: the build never installs from a manifest signed before it. A value that is set but is
//! not plain digits, or is earlier than the day the v2 key was made, stops the build here: a release must not
//! carry a rule that is silently off. Unset is a development build; at run time it refuses every manifest
//! (`Refusal::NoBuildTime`), visibly.

/// `policy::V2_KEY_CREATED` (2026-11-11T00:00:00Z). A test holds the two to the same number.
const EARLIEST: u64 = 1_794_355_200;

fn main() {
    println!("cargo:rerun-if-env-changed=BEEBEEB_BUILD_NOT_BEFORE");
    let mark = match std::env::var("BEEBEEB_BUILD_NOT_BEFORE") {
        Err(_) => "unset".to_string(),
        Ok(text) => {
            let plain = !text.is_empty() && text.len() <= 12 && text.bytes().all(|b| b.is_ascii_digit());
            match text.parse::<u64>() {
                Ok(time) if plain && time >= EARLIEST => text,
                _ => panic!("BEEBEEB_BUILD_NOT_BEFORE={text:?} is not a build time: unix seconds, at least {EARLIEST}"),
            }
        }
    };
    println!("cargo:rustc-env=BEEBEEB_UPDATER_BUILD_MARK=beebeeb-updater-not-before={mark};");
    test_key();
}

/// `BEEBEEB_UPDATER_TEST_PUBKEY` (the form of `keys/updater-v2.pub`) replaces the trusted v2 key in this build, for
/// the update's real check. A CI runner builds what ships, so the build stops there.
fn test_key() {
    println!("cargo:rustc-check-cfg=cfg(beebeeb_updater_test_key)");
    for name in ["BEEBEEB_UPDATER_TEST_PUBKEY", "CI", "GITHUB_ACTIONS"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let Some(key) = std::env::var_os("BEEBEEB_UPDATER_TEST_PUBKEY") else {
        return;
    };
    for runner in ["CI", "GITHUB_ACTIONS"] {
        assert!(
            std::env::var_os(runner).is_none_or(|value| value.is_empty()),
            "BEEBEEB_UPDATER_TEST_PUBKEY is set on a CI runner ({runner}): no build made there may trust a test key"
        );
    }
    let base64 = |byte: u8| byte.is_ascii_alphanumeric() || b"+/=\r\n".contains(&byte);
    assert!(
        key.to_str()
            .is_some_and(|key| !key.is_empty() && key.bytes().all(base64)),
        "BEEBEEB_UPDATER_TEST_PUBKEY is not a public key file's content"
    );
    println!("cargo:rustc-cfg=beebeeb_updater_test_key");
}
