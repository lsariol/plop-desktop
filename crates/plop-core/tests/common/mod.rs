//! A PC that runs the engine, and a phone that speaks the protocol by hand, so it can also break it.

// Each test file uses its own part of this.
#![allow(dead_code)]

pub mod road;

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use plop_core::{
    Account, Command, Engine, Event, Events, Id, MemorySecrets, Notice, Options, Reply, Snapshot,
    Timing, Transfer, TransferState,
};
use plop_fake::{FakeServer, INVITE, NewTransfer};
use plop_protocol::{
    Bytes, Codec, ContentKey, FileDigest, FileEntry, Hash, Identity, Manifest, Outcome, Route,
    SEAL_OVERHEAD, Sealer, Signature, Trailer, encode_piece, open_key, piece_hash, seal_key,
    sha256, sign_receipt, sign_transfer, verify_transfer,
};

pub const CHUNK: u64 = 256 << 10;
const PATIENCE: Duration = Duration::from_secs(120);

/// A folder of its own under the system's temporary one, removed afterwards.
pub struct TempFolder(pub PathBuf);

impl TempFolder {
    pub fn new() -> Self {
        let name = Id::random().0.map(|b| format!("{b:02x}")).concat();
        let folder = std::env::temp_dir().join(format!("plop-core-test-{name}"));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        // A dropped engine's last tasks close the database a moment later.
        let mut tries = 0..200;
        while std::fs::remove_dir_all(&self.0).is_err() && self.0.exists() {
            if tries.next().is_none() {
                eprintln!("{} is still in use, so it stays", self.0.display());
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub struct Desk {
    pub engine: Option<Engine>,
    pub events: Events,
    pub options: Options,
    pub folder: TempFolder,
    /// Every notice so far.
    pub notices: Vec<Notice>,
}

impl Desk {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut Options)) -> Self {
        let folder = TempFolder::new();
        let secrets = Arc::new(MemorySecrets::default());
        let mut options = Options::new(
            folder.0.join("data"),
            folder.0.join("received"),
            secrets,
            env!("CARGO_PKG_VERSION"),
        );
        options.timing = Timing {
            first_retry: Duration::from_millis(30),
            longest_retry: Duration::from_millis(300),
            poll: Duration::from_millis(500),
            open_direct: Duration::from_secs(20),
            ..Timing::default()
        };
        change(&mut options);
        let engine = Engine::start(options.clone()).unwrap();
        Self {
            events: engine.events(),
            engine: Some(engine),
            options,
            folder,
            notices: vec![],
        }
    }

    pub fn engine(&self) -> &Engine {
        self.engine.as_ref().expect("Plop is running")
    }

    pub fn snapshot(&self) -> Snapshot {
        self.engine().snapshot()
    }

    pub async fn run(&self, command: Command) -> Reply {
        self.engine().run(command).await.unwrap()
    }

    /// Makes an account whose first device this is.
    pub async fn register(&mut self, server: &FakeServer) {
        self.run(Command::Register {
            server: server.url.clone(),
            invite: INVITE.into(),
            username: "someone".into(),
            password: "password".into(),
            device_name: "Desk".into(),
        })
        .await;
        self.until_online().await;
    }

    /// The desk's own keys, as they're stored, to act for it where a test needs that.
    pub fn identity(&self) -> Identity {
        let stored = self.options.secrets.load("keys").unwrap().unwrap();
        let newest = &stored[stored.len() - 40..];
        let key_no = u64::from_be_bytes(newest[..8].try_into().unwrap());
        let signing = stored[1..33].try_into().unwrap();
        Identity::from_secrets(signing, newest[8..].try_into().unwrap(), key_no).unwrap()
    }

    pub async fn until_online(&mut self) {
        self.until("being online", |s| {
            s.connection == plop_core::Connection::Online
        })
        .await;
    }

    /// Makes every use of a table fail until it's given back, like a database in trouble.
    pub fn take_table(&self, name: &'static str) -> impl FnOnce() + use<> {
        let file = self.options.data_folder.join("plop.db");
        let rename = move |from: &str, to: &str| {
            let db = rusqlite::Connection::open(&file).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            db.execute_batch(&sql).unwrap();
        };
        let away = format!("{name}_away");
        rename(name, &away);
        move || rename(&away, name)
    }

    /// Stops Plop at once, as a crash or a restart of the PC would.
    pub fn stop(&mut self) {
        self.engine = None;
    }

    pub fn start(&mut self) {
        let engine = Engine::start(self.options.clone()).unwrap();
        self.events = engine.events();
        self.engine = Some(engine);
    }

    /// Stops and starts it as another program would: nothing of the old one is still going on.
    pub async fn restart(&mut self) {
        self.stop();
        let database = self.options.data_folder.join("plop.db");
        until(|| {
            let mut alone = std::fs::File::options();
            alone.read(true).share_mode(0).open(&database).is_ok()
        })
        .await;
        self.start();
    }

    pub fn account(&self) -> (Id, Id) {
        match self.snapshot().account {
            Account::Ready(signed_in) | Account::Waiting(signed_in) => {
                (signed_in.account, signed_in.device)
            }
            Account::SignedOut { why } => panic!("signed out: {why:?}"),
        }
    }

    /// Waits until the snapshot is as wanted, and returns it.
    pub async fn until(&mut self, what: &str, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let waiting = async {
            loop {
                let snapshot = self.engine.as_ref().unwrap().snapshot();
                if wanted(&snapshot) {
                    return snapshot;
                }
                self.next_event().await;
            }
        };
        match tokio::time::timeout(PATIENCE, waiting).await {
            Ok(snapshot) => snapshot,
            Err(_) => panic!("waited too long for {what}: {:#?}", self.snapshot()),
        }
    }

    async fn next_event(&mut self) -> Event {
        let event = self.events.next().await.expect("Plop is running");
        if let Event::Notice(notice) = &event {
            self.notices.push(notice.clone());
        }
        event
    }

    pub async fn until_notice(&mut self, what: &str, wanted: impl Fn(&Notice) -> bool) -> Notice {
        let waiting = async {
            loop {
                if let Some(found) = self.notices.iter().find(|n| wanted(n)) {
                    return found.clone();
                }
                self.next_event().await;
            }
        };
        match tokio::time::timeout(PATIENCE, waiting).await {
            Ok(notice) => notice,
            Err(_) => panic!("waited too long for {what}: {:#?}", self.notices),
        }
    }

    pub async fn until_transfer(
        &mut self,
        id: &Id,
        what: &str,
        wanted: impl Fn(&Transfer) -> bool,
    ) -> Transfer {
        let found = |s: &Snapshot| s.transfers.iter().find(|t| t.id == *id).cloned();
        let snapshot = self
            .until(what, |s| found(s).is_some_and(|t| wanted(&t)))
            .await;
        found(&snapshot).unwrap()
    }

    pub async fn until_state(&mut self, id: &Id, state: TransferState) -> Transfer {
        self.until_transfer(id, &format!("{state:?}"), |t| t.state == state)
            .await
    }

    pub fn received(&self) -> &Path {
        &self.options.receive_folder
    }

    /// Whether nothing is left of unfinished transfers.
    pub fn has_no_leftovers(&self) -> bool {
        !self.received().join(".plop-partial").exists()
    }

    /// The folder a transfer's files are in until it's complete.
    pub fn partial(&self, id: &Id) -> PathBuf {
        let name = id.0.map(|b| format!("{b:02x}")).concat();
        let all = std::fs::read_dir(self.received().join(".plop-partial")).unwrap();
        let mut folders = all.map(|own| own.unwrap().path().join(&name));
        folders.find(|f| f.is_dir()).expect("it's being received")
    }

    pub fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.folder.0.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// The names of the tags, sorted, and how many items have each.
    pub async fn tags(&self) -> Vec<(String, u64)> {
        let tags = self.engine().tags().await.unwrap();
        tags.into_iter().map(|tag| (tag.name, tag.count)).collect()
    }

    /// Waits until the tags are these, with so many items each.
    pub async fn until_tags(&self, wanted: &[(&str, u64)]) {
        let wanted: Vec<(String, u64)> = wanted
            .iter()
            .map(|(name, n)| ((*name).to_owned(), *n))
            .collect();
        for _ in 0..4_800 {
            if self.tags().await == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(self.tags().await, wanted, "waited too long");
    }

    /// Waits until this is the newest state of the server's tags that Plop has.
    pub async fn until_tags_known(&self, revision: i64) {
        let db = rusqlite::Connection::open(self.options.data_folder.join("plop.db")).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        let sql = "SELECT ifnull(max(value), '') FROM meta WHERE key = 'tags_revision'";
        let known = || {
            db.query_row(sql, [], |row| row.get::<_, String>(0))
                .unwrap()
        };
        until(|| known() == revision.to_string()).await;
    }

    pub async fn tag(&self, name: &str) -> Id {
        let tags = self.engine().tags().await.unwrap();
        let tag = tags.iter().find(|tag| tag.name == name);
        tag.unwrap_or_else(|| panic!("no tag {name}")).id
    }

    pub async fn send(&self, to: Id, text: Option<&str>, files: Vec<PathBuf>) -> Id {
        let reply = self
            .run(Command::Send {
                to,
                text: text.map(str::to_owned),
                tags: vec![],
                files,
            })
            .await;
        match reply {
            Reply::Sending(id) => id,
            other => panic!("{other:?}"),
        }
    }
}

/// Waits until something outside the desk is as wanted.
pub async fn until(wanted: impl Fn() -> bool) {
    for _ in 0..4_800 {
        if wanted() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("waited too long");
}

/// Bytes that don't compress, the same for the same seed.
pub fn noise(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    };
    let mut bytes: Vec<u8> = std::iter::repeat_with(&mut next)
        .take(size / 8 + 1)
        .flatten()
        .collect();
    bytes.truncate(size);
    bytes
}

/// A trusted phone with its keys in hand.
pub struct Phone<'a> {
    pub server: &'a FakeServer,
    pub identity: Identity,
    pub account: Id,
    pub desk: Id,
    pub id: Id,
}

/// A transfer the phone made, ready to be changed before it's sent.
pub struct Parcel {
    pub id: Id,
    pub manifest: Manifest,
    pub sealer: Sealer,
    pub new: NewTransfer,
    pub chunks: Vec<Vec<u8>>,
    pub trailer: Vec<u8>,
}

impl<'a> Phone<'a> {
    /// A phone the desk trusts already. The desk hears of it over its event connection.
    pub async fn new(server: &'a FakeServer, desk: &mut Desk) -> Self {
        let phone = Self::stranger(server, desk).await;
        server.introduce(&phone.account, &desk.identity(), &phone.identity);
        let id = phone.id;
        let is_trusted = |s: &Snapshot| s.devices.iter().any(|d| d.id == id && d.trusted);
        desk.until("trusting the phone", is_trusted).await;
        phone
    }

    /// A device the server lists as trusted, but nobody approved.
    pub async fn stranger(server: &'a FakeServer, desk: &mut Desk) -> Self {
        let (account, me) = desk.account();
        let identity = Identity::generate();
        let id = server.add_device(
            &account,
            "Phone",
            identity.statement(&account),
            &["stored", "gzip", "zstd"],
        );
        Self {
            server,
            identity,
            account,
            desk: me,
            id,
        }
    }

    fn route(&self, transfer: Id, key_no: u64) -> Route {
        Route {
            account: self.account,
            transfer,
            sender: self.id,
            destination: self.desk,
            key_no,
        }
    }

    pub fn pack(&self, desk: &Desk, text: Option<&str>, files: &[(&str, &[u8])]) -> Parcel {
        let entries = files.iter().map(|(name, content)| FileEntry {
            name: (*name).to_owned(),
            size: content.len() as u64,
            media_type: None,
            modified_at: None,
        });
        let manifest = Manifest {
            v: 1,
            created_at: 1_797_897_600,
            text: text.map(str::to_owned),
            tags: vec![],
            chunk_size: CHUNK,
            files: entries.collect(),
        };
        let contents: Vec<&[u8]> = files.iter().map(|(_, content)| *content).collect();
        self.pack_as(desk, manifest, &contents)
    }

    /// Seals contents under a manifest, whether or not they agree.
    pub fn pack_as(&self, desk: &Desk, manifest: Manifest, contents: &[&[u8]]) -> Parcel {
        let id = Id::random();
        let (key, sealer) = {
            let key = ContentKey::random();
            let sealer = Sealer::new(id, &key);
            (key, sealer)
        };
        let desk_keys = desk.identity().statement(&self.account);
        let route = self.route(id, desk_keys.key_no);
        let sealed_key = seal_key(&route, &desk_keys.enc_pub, &key).unwrap();
        let sealed_manifest = sealer.seal_manifest(&serde_json::to_vec(&manifest).unwrap());
        let signature = sign_transfer(&self.identity, &route, &sealed_key, &sealed_manifest);
        let first = manifest.first_chunks();
        let piece = |chunk| manifest.piece(&first, chunk).unwrap();
        let total = if contents.is_empty() {
            0
        } else {
            manifest.chunks()
        };
        let data = |chunk: u64| {
            let piece = piece(chunk);
            let content = contents[piece.place.file as usize];
            let end = (piece.offset + piece.size).min(content.len() as u64) as usize;
            &content[piece.offset as usize..end]
        };
        let chunks = (0..total)
            .map(|chunk| {
                let coded = encode_piece(Codec::Zstd, data(chunk));
                sealer.seal_chunk(&piece(chunk).place, &coded)
            })
            .collect();
        let mut hashes = (0..total).map(|chunk| piece_hash(data(chunk)));
        let digests = manifest.files.iter().map(|file| {
            let mut digest = FileDigest::new(file.size, manifest.chunk_size);
            let count = file.size.div_ceil(manifest.chunk_size) as usize;
            hashes.by_ref().take(count).for_each(|h| digest.add(&h));
            digest.finish()
        });
        let trailer = Trailer {
            v: 1,
            digests: if total == 0 && manifest.chunks() > 0 {
                vec![]
            } else {
                digests.collect()
            },
        };
        let new = NewTransfer {
            id,
            destination_id: self.desk,
            key_no: desk_keys.key_no,
            sealed_key: Bytes(sealed_key),
            sealed_manifest: Bytes(sealed_manifest),
            signature,
            chunks: manifest.chunks(),
            bytes: manifest.total_size() + manifest.chunks() * (SEAL_OVERHEAD as u64 + 1),
            direct: false,
        };
        Parcel {
            id,
            trailer: trailer.seal(&sealer),
            manifest,
            sealer,
            new,
            chunks,
        }
    }

    pub fn create(&self, parcel: &Parcel) {
        self.server
            .create(&self.account, &self.id, parcel.new.clone());
    }

    pub fn upload(&self, parcel: &Parcel, chunks: impl IntoIterator<Item = usize>) {
        for chunk in chunks {
            let sealed = parcel.chunks[chunk].clone();
            self.server.put_chunk(&parcel.id, chunk as u64, sealed);
        }
    }

    pub fn complete(&self, parcel: &Parcel) {
        self.server
            .complete(&self.id, &parcel.id, parcel.trailer.clone());
    }

    /// Sends a whole parcel.
    pub fn send(&self, parcel: &Parcel) -> Id {
        self.create(parcel);
        self.upload(parcel, 0..parcel.chunks.len());
        self.complete(parcel);
        parcel.id
    }

    /// Opens what the desk sent, checking everything a phone would. Returns the files' contents.
    pub fn unpack(&self, id: &Id) -> (Manifest, Vec<Vec<u8>>) {
        let record = self.server.transfer(id).expect("it's on the server");
        let read = |name: &str| -> Bytes { serde_json::from_value(record[name].clone()).unwrap() };
        let (key, sealed_manifest) = (read("sealed_key"), read("sealed_manifest"));
        let route = Route {
            account: self.account,
            transfer: *id,
            sender: self.desk,
            destination: self.id,
            key_no: record["key_no"].as_u64().unwrap(),
        };
        let signature = serde_json::from_value(record["signature"].clone()).unwrap();
        let sender = self.server.sign_pub(&self.account, &self.desk);
        verify_transfer(&route, &sender, &key.0, &sealed_manifest.0, &signature).unwrap();
        let sealer = Sealer::new(*id, &open_key(&route, &self.identity, &key.0).unwrap());
        let manifest = Manifest::open(&sealer, &sealed_manifest.0).unwrap();
        let trailer = read("sealed_trailer");
        let trailer = Trailer::open(&sealer, &trailer.0, manifest.files.len()).unwrap();

        let first = manifest.first_chunks();
        let mut contents = vec![vec![]; manifest.files.len()];
        let mut digests: Vec<FileDigest> = manifest
            .files
            .iter()
            .map(|f| FileDigest::new(f.size, manifest.chunk_size))
            .collect();
        let stored = self.server.stored(id);
        assert_eq!(stored.len() as u64, manifest.chunks());
        for (chunk, mut sealed) in stored {
            let piece = manifest.piece(&first, chunk).unwrap();
            let coded = sealer.open_chunk(&piece.place, &mut sealed).unwrap();
            let data = plop_protocol::decode_piece(coded, piece.size).unwrap();
            digests[piece.place.file as usize].add(&piece_hash(&data));
            contents[piece.place.file as usize].extend_from_slice(&data);
        }
        let digests: Vec<Hash> = digests.into_iter().map(FileDigest::finish).collect();
        assert_eq!(digests, trailer.digests);
        (manifest, contents)
    }

    /// Signs for a transfer the desk sent.
    pub fn sign_for(&self, id: &Id, outcome: Outcome) {
        let receipt = self.receipt_by(&self.identity, id, outcome);
        self.server.receipt(&self.id, id, outcome, receipt);
    }

    /// The receipt for a transfer the desk sent, signed with any keys.
    pub fn receipt_by(&self, signer: &Identity, id: &Id, outcome: Outcome) -> Signature {
        let record = self.server.transfer(id).unwrap();
        let manifest: Bytes = serde_json::from_value(record["sealed_manifest"].clone()).unwrap();
        let route = Route {
            account: self.account,
            transfer: *id,
            sender: self.desk,
            destination: self.id,
            key_no: record["key_no"].as_u64().unwrap(),
        };
        sign_receipt(signer, &route, &sha256(&manifest.0), outcome)
    }
}

/// The second desk scans the code the first one shows.
pub async fn join_by_link(one: &mut Desk, two: &mut Desk) {
    one.run(Command::Invite).await;
    let invite = one.until("a code", |s| s.invite.is_some()).await.invite;
    let link = invite.unwrap().link;
    let device_name = "Second".into();
    two.run(Command::JoinLink { link, device_name }).await;
    let is_ready = |s: &Snapshot| {
        matches!(s.account, Account::Ready(_))
            && s.devices.iter().filter(|d| d.trusted).count() >= 2
    };
    two.until("being trusted", is_ready).await;
    one.until("trusting it", is_ready).await;
    two.until_online().await;
}
