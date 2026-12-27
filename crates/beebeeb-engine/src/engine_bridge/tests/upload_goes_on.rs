//! A large upload that goes on (`engine_bridge/upload_goes_on.rs`): the same version, the same sealed pieces, and never
//! another copy or another session.

use super::*;
use crate::engine_bridge::upload_goes_on::{GoesOn, restore, start_in};
use beebeeb_core::chunk_stream::{ChunkDecryptor, ChunkEncryptor, ExpectedChunkFormat};
use beebeeb_core::kdf::FileKey;
use std::collections::BTreeSet;

const ID: &str = "11111111-1111-4111-8111-111111111111";
const KEY: [u8; 32] = [0xA7; 32];
const SIZE: usize = 10_000;
const PIECE: usize = 1024;

/// A staged copy of ten pieces, its session, and the folder its plan is kept in.
struct Upload {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    payload: PathBuf,
    plain: Vec<u8>,
    session: UploadResume,
}

fn upload() -> Upload {
    let temp = tempfile::tempdir().unwrap();
    let plain: Vec<u8> = b"words of the film ".iter().copied().cycle().take(SIZE).collect();
    let payload = temp.path().join("film.bin");
    std::fs::write(&payload, &plain).unwrap();
    let session = UploadResume {
        op_id: "op-1".into(),
        payload_path: payload.to_string_lossy().into_owned(),
        payload_size: SIZE as i64,
        payload_mtime_ns: payload_mtime_ns(&payload),
        upload_session_id: "session".into(),
        server_file_id: ID.into(),
        object_version_id: "object".into(),
        chunk_size_bytes: PIECE as i64,
        chunk_count: 10,
        acked_chunks: 0,
        metadata_applied: true,
        is_create: true,
        self_minted: true,
        completed_version: None,
        completed_object_version_id: None,
        completed_mime_type: None,
    };
    Upload {
        dir: temp.path().join("going-out").join("op-1"),
        _temp: temp,
        payload,
        plain,
        session,
    }
}

impl Upload {
    fn first_writer(&self) -> ChunkEncryptor {
        ChunkEncryptor::from_reader_with_file_key(
            FileKey::from_bytes(KEY),
            ID,
            SIZE as u64,
            PIECE as u64,
            std::fs::File::open(&self.payload).unwrap(),
        )
        .unwrap()
    }

    fn start(&self, staged_hash: Option<&str>) -> GoesOn {
        start_in(self.dir.clone(), &self.session, &self.payload, staged_hash).expect("the plan is made")
    }

    fn restore(&self, staged_hash: Option<&str>) -> Option<GoesOn> {
        restore(self.dir.clone(), &self.session, &self.payload, staged_hash)
    }

    /// Pieces 0 to 4 are sealed, and the server has 0, 1 and 3. Returns the frames and the first writer.
    fn sent_until_4(&self, staged_hash: Option<&str>) -> (Vec<Vec<u8>>, ChunkEncryptor) {
        let mut writer = self.first_writer();
        let mut goes_on = self.start(staged_hash);
        let frames = (0..5).map(|index| goes_on.frame(index, &mut writer, None).unwrap()).collect();
        for index in [0, 1, 3] {
            goes_on.landed(index);
        }
        (frames, writer)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

#[test]
fn an_upload_goes_on_with_the_same_version() {
    let upload = upload();
    let hash = sha256_hex(&upload.plain);
    let (mut frames, first) = upload.sent_until_4(Some(&hash));

    let mut goes_on = upload.restore(Some(&hash)).expect("it goes on");
    assert_eq!(goes_on.held(), BTreeSet::from([0, 1, 3]));
    let mut writer = goes_on.writer(FileKey::from_bytes(KEY)).unwrap();
    assert_eq!(goes_on.frame(2, &mut writer, None).unwrap(), frames[2]);
    assert_eq!(goes_on.frame(4, &mut writer, None).unwrap(), frames[4]);
    goes_on.landed(2);
    goes_on.landed(4);
    for index in 5..10 {
        frames.push(goes_on.frame(index, &mut writer, None).unwrap());
        goes_on.landed(index);
    }
    writer.finish().unwrap();
    assert_eq!(goes_on.held(), (0..10).collect::<BTreeSet<u64>>());

    let mut reader = ChunkDecryptor::for_version_with_file_key(
        FileKey::from_bytes(KEY),
        ID,
        ExpectedChunkFormat::V2,
        Some(first.version_commitment_after(None).unwrap()),
    );
    let mut opened = Vec::new();
    for frame in &frames {
        opened.extend_from_slice(&reader.push_frame(frame).unwrap().data);
    }
    assert_eq!(opened, upload.plain);
}

#[test]
fn another_copy_starts_over() {
    let upload = upload();
    upload.sent_until_4(None);
    let mut other = upload.plain.clone();
    other[10] ^= 1;
    std::fs::write(&upload.payload, &other).unwrap();
    assert!(upload.restore(None).is_none(), "a piece that was sent has other bytes now");
}

#[test]
fn a_copy_damaged_after_the_last_sealed_piece_starts_over() {
    let upload = upload();
    let hash = sha256_hex(&upload.plain);
    upload.sent_until_4(Some(&hash));
    let mut other = upload.plain.clone();
    other[SIZE - 1] ^= 1;
    std::fs::write(&upload.payload, &other).unwrap();
    assert!(upload.restore(Some(&hash)).is_none(), "the copy is not the one that was staged");
}

#[test]
fn another_session_starts_over() {
    let mut upload = upload();
    upload.sent_until_4(None);
    upload.session.upload_session_id = "another".into();
    assert!(upload.restore(None).is_none());
}

#[test]
fn a_piece_left_half_done_goes() {
    let upload = upload();
    upload.sent_until_4(None);
    let half = upload.dir.join("chunk-00000005.bbcipher");
    std::fs::write(&half, b"half").unwrap();
    assert!(upload.restore(None).is_some());
    assert!(!half.exists());
}

#[test]
fn the_plan_holds_no_key() {
    let upload = upload();
    upload.sent_until_4(None);
    let plan = std::fs::read_to_string(upload.dir.join("plan.json")).unwrap();
    let hex: String = KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(!plan.to_lowercase().contains(&hex));
    assert!(!plan.contains(&serde_json::to_string(&KEY).unwrap()));
    assert!(!plan.contains("words of the film"));
}
