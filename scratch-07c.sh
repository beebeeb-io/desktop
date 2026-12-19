#!/bin/bash
cd crates/beebeeb-engine
RUST_TEST_NOCAPTURE=1 cargo test --locked --test revoked_session_to_sign_in > /tmp/o07c-$$.txt 2>&1
echo rc=$?
grep -E "DBG|test result|^error" -A3 /tmp/o07c-$$.txt | cut -c1-3000 | head -40
rm -f /tmp/o07c-$$.txt
