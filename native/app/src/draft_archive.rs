//! App-owned revision history. The database holds native records, never whole saves.

use external_cas_tray::{
    DocumentSummary, MAX_FILE_BYTES, MAX_PROJECT_BYTES, ProjectDraft, ProjectManifest,
    TrayDocument, live_draft::LiveDraftSource, native_snapshot::NativeSnapshotSource, saves::SaveDraftSource, sha256,
};
use external_cas_tray::verified_forms::{
    VerifiedForms, draft::{AppearanceDraft, MAX_ARCHIVE_BYTES, rebase::{RebaseChoice, RebaseEvidence, RebaseKey, RebaseReview}},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::Duration,
};

const STORE_NAME: &str = "draft-history-v1.sqlite3";
const APPLICATION_ID: i64 = 0x4543_4153;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Origin {
    Save,
    Tray,
    Live,
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredHead {
    pub tab: String,
    pub generation: u64,
    pub path: PathBuf,
    pub origin: Origin,
    pub sim_id: u64,
    pub label: String,
    pub title: String,
    pub revision: String,
    pub parent: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftRevision {
    version: u32,
    draft_revision: u64,
    source: Source,
}

#[derive(Serialize, Deserialize)]
enum Source {
    Save {
        pinned: SaveDraftSource,
        originals: Vec<String>,
        current: Vec<String>,
    },
    Tray {
        directory: PathBuf,
        manifest: ProjectManifest,
        manifest_sha256: String,
        originals: Vec<Document>,
        current: Vec<Document>,
    },
    Live {
        pinned: LiveDraftSource,
        original: String,
        current: String,
    },
    Snapshot { pinned: NativeSnapshotSource, original: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    filename: String,
    sha256: String,
    // Native SimData messages are separate objects. The other spans retain
    // the exact envelope, protobuf lengths, opaque fields and file suffix.
    pieces: Vec<String>,
}

pub struct Archive {
    database: PathBuf,
    identity: (u64, u64),
    conn: Connection,
    stage_advance: Option<(String, u64, StageVersion)>,
}

#[derive(Clone)]
pub(crate) struct AppearanceHead {
    pub(crate) id: String,
    pub(crate) form_flag: u32,
    pub(crate) revision: String,
}

const APPEARANCE_BRANCH_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS appearance_branches_v1 (
    branch TEXT PRIMARY KEY NOT NULL,
    export_sha256 TEXT NOT NULL,
    form_flag INTEGER NOT NULL,
    revision TEXT NOT NULL,
    journal_sha256 TEXT NOT NULL,
    journal BLOB NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS appearance_rebases_v1 (
    branch TEXT NOT NULL,
    result_revision TEXT NOT NULL,
    evidence BLOB NOT NULL,
    evidence_sha256 TEXT NOT NULL,
    PRIMARY KEY (branch, result_revision),
    FOREIGN KEY (branch) REFERENCES appearance_branches_v1(branch)
) WITHOUT ROWID;";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StageVersion {
    owner: Option<(String, i64)>,
    serial: i64,
    digest: Option<String>,
}

pub(crate) struct Staged {
    pub(crate) version: StageVersion,
    pub(crate) checkpoint: Option<Vec<u8>>,
}

const SCHEMA: &str = "
CREATE TABLE draft_objects (
    digest TEXT PRIMARY KEY NOT NULL,
    content BLOB NOT NULL
) WITHOUT ROWID;
CREATE TABLE draft_tabs (
    tab TEXT PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    visible INTEGER NOT NULL CHECK(visible IN (0, 1)),
    FOREIGN KEY(tab, generation) REFERENCES draft_revisions(tab, generation)
) WITHOUT ROWID;
CREATE TABLE draft_revisions (
    tab TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    source_path TEXT NOT NULL,
    origin INTEGER NOT NULL CHECK(origin IN (0, 1)),
    sim_id TEXT NOT NULL,
    label TEXT NOT NULL,
    title TEXT NOT NULL,
    revision TEXT NOT NULL REFERENCES draft_objects(digest),
    parent INTEGER CHECK(parent > 0 AND parent < generation),
    PRIMARY KEY(tab, generation),
    FOREIGN KEY(tab, parent) REFERENCES draft_revisions(tab, generation)
) WITHOUT ROWID;
";

const STAGED_SCHEMA: &str = "
CREATE TABLE draft_staged (
    tab TEXT PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    serial INTEGER NOT NULL CHECK(serial > 0),
    digest TEXT,
    checkpoint BLOB,
    CHECK((digest IS NULL) = (checkpoint IS NULL)),
    FOREIGN KEY(tab, generation) REFERENCES draft_revisions(tab, generation)
) WITHOUT ROWID;
";

const LIVE_REVISIONS_SCHEMA: &str = "
CREATE TABLE draft_revisions_live_migration (
    tab TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    source_path TEXT NOT NULL,
    origin INTEGER NOT NULL CHECK(origin IN (0, 1, 2)),
    sim_id TEXT NOT NULL,
    label TEXT NOT NULL,
    title TEXT NOT NULL,
    revision TEXT NOT NULL REFERENCES draft_objects(digest),
    parent INTEGER CHECK(parent > 0 AND parent < generation),
    CHECK((origin = 2) = (source_path = '')),
    PRIMARY KEY(tab, generation),
    FOREIGN KEY(tab, parent) REFERENCES draft_revisions(tab, generation)
) WITHOUT ROWID;
";

type Result<T> = std::result::Result<T, String>;

fn migrate_revisions(conn: &Connection, expected: &str, target_schema: &str) -> Result<()> {
    let actual: String = conn
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name='draft_revisions'",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    let dependent: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE tbl_name='draft_revisions' AND type IN ('index', 'trigger') AND sql IS NOT NULL)",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    let normalize = |sql: &str| sql.trim().trim_end_matches(';')
        .replace("\"draft_revisions\"", "draft_revisions")
        .split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    if dependent || normalize(expected) != normalize(&actual) {
        return Err(
            "Unexpected revision table or dependent schema; the legacy archive was retained".into(),
        );
    }
    conn.execute_batch(target_schema).map_err(error)?;
    let count: i64 = conn
        .query_row("SELECT count(*) FROM draft_revisions", [], |row| row.get(0))
        .map_err(error)?;
    let copied = conn
        .execute(
            "INSERT INTO draft_revisions_live_migration
         SELECT tab, generation, source_path, origin, sim_id, label, title, revision, parent
         FROM draft_revisions",
            [],
        )
        .map_err(error)?;
    if i64::try_from(copied).map_err(error)? != count {
        return Err("The revision migration did not copy the complete history".into());
    }
    conn.execute_batch(
        "DROP TABLE draft_revisions;
         ALTER TABLE draft_revisions_live_migration RENAME TO draft_revisions;",
    )
    .map_err(error)?;
    if conn
        .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
        .optional()
        .map_err(error)?
        .is_some()
    {
        return Err("The revision migration found an unverifiable history or staged owner".into());
    }
    Ok(())
}

fn migrate_live_revisions(conn: &Connection) -> Result<()> {
    let marker = "CREATE TABLE draft_revisions";
    let (_, fields) = SCHEMA.split_once(marker).expect("legacy revision schema");
    migrate_revisions(conn, &format!("{marker}{fields}"), LIVE_REVISIONS_SCHEMA)
}

fn migrate_snapshot_revisions(conn: &Connection) -> Result<()> {
    let expected = LIVE_REVISIONS_SCHEMA.replace("draft_revisions_live_migration", "draft_revisions");
    let target = LIVE_REVISIONS_SCHEMA.replace("origin IN (0, 1, 2)", "origin IN (0, 1, 2, 3)")
        .replace("CHECK((origin = 2)", "CHECK((origin IN (2, 3))");
    migrate_revisions(conn, &expected, &target)
}

impl Archive {
    pub fn open(root: &Path) -> Result<Self> {
        check_path(root)?;
        if root.components().any(|part| {
            matches!(part, Component::Normal(name)
            if name.to_string_lossy().eq_ignore_ascii_case("the sims 4"))
        }) {
            return Err("The draft archive must be outside the game profile".into());
        }
        fs::create_dir_all(root).map_err(error)?;
        check_path(root)?;
        let database = root.join(STORE_NAME);
        check_database_paths(&database)?;
        let mut conn = Connection::open_with_flags(
            &database,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(error)?;
        let identity =
            check_database_paths(&database)?.ok_or("Draft archive database is absent")?;
        conn.busy_timeout(Duration::from_secs(2)).map_err(error)?;
        // SQLite's table-copy migration preserves the other tables' foreign
        // keys. Check the upgraded graph inside the transaction before commit.
        conn.pragma_update(None, "foreign_keys", false)
            .map_err(error)?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(error)?;
        let journal_mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .map_err(error)?;
        if journal_mode != "delete" {
            return Err("The draft archive requires its verified rollback journal mode".into());
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let id: i64 = tx
            .pragma_query_value(None, "application_id", |row| row.get(0))
            .map_err(error)?;
        let version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(error)?;
        if id == 0 && version == 0 {
            let existing: i64 = tx
                .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
                .map_err(error)?;
            if existing != 0 {
                return Err("Draft archive path already contains a different database".into());
            }
            tx.execute_batch(SCHEMA).map_err(error)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)
                .map_err(error)?;
        } else if id != APPLICATION_ID || !(1..=4).contains(&version) {
            return Err("Unsupported draft archive identity or version".into());
        }
        if version < 2 {
            tx.execute_batch(STAGED_SCHEMA).map_err(error)?;
        }
        if version < 3 {
            migrate_live_revisions(&tx)?;
            tx.pragma_update(None, "user_version", 3).map_err(error)?;
        }
        if version < 4 {
            migrate_snapshot_revisions(&tx)?;
            tx.pragma_update(None, "user_version", 4).map_err(error)?;
        }
        tx.execute_batch(APPEARANCE_BRANCH_SCHEMA).map_err(error)?;
        if check_database_paths(&database)? != Some(identity) {
            return Err("The draft archive changed identity during schema verification".into());
        }
        tx.commit().map_err(error)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(error)?;
        Ok(Self {
            database,
            identity,
            conn,
            stage_advance: None,
        })
    }

    fn check_identity(&self) -> Result<()> {
        if check_database_paths(&self.database)? != Some(self.identity) {
            return Err("The draft archive moved or changed filesystem identity".into());
        }
        Ok(())
    }

    pub(crate) fn appearance_heads(&self, seal: &VerifiedForms) -> Result<Vec<AppearanceHead>> {
        self.check_identity()?;
        let mut statement=self.conn.prepare(
            "SELECT branch, form_flag, revision FROM appearance_branches_v1
             WHERE export_sha256 = ?1 ORDER BY form_flag, branch",
        ).map_err(error)?;
        let rows=statement.query_map([seal.export_sha256()],|row|Ok(AppearanceHead {
            id:row.get(0)?, form_flag:row.get(1)?, revision:row.get(2)?,
        })).map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }

    pub(crate) fn put_appearance_branch(
        &mut self, draft:&AppearanceDraft, expected_revision:Option<&str>,
    )->Result<()> {
        self.write_appearance_branch(draft,expected_revision,None)
    }

    pub(crate) fn appearance_rebase_heads_current(&self,draft:&AppearanceDraft,evidence:&RebaseEvidence)->Result<bool>{
        self.check_identity()?;
        appearance_rebase_heads_match(&self.conn,draft,evidence)
    }

    pub(crate) fn put_appearance_rebase(
        &mut self,draft:&AppearanceDraft,review:&RebaseReview,decisions:&BTreeMap<RebaseKey,RebaseChoice>,
    )->Result<()>{
        let evidence=review.evidence();
        self.write_appearance_branch(draft,Some(&evidence.current_revision),Some((evidence,decisions)))
    }

    fn write_appearance_branch(
        &mut self,draft:&AppearanceDraft,expected_revision:Option<&str>,
        rebase:Option<(&RebaseEvidence,&BTreeMap<RebaseKey,RebaseChoice>)>,
    )->Result<()>{
        self.check_identity()?;
        if draft.predecessor_revision()!=expected_revision
            || expected_revision.is_none()&&draft.history_position()!=(0,0)
        {
            return Err("Publish only a fresh local branch or its exact next revision.".into())
        }
        let bytes=draft.archive_bytes().map_err(error)?;
        let digest=sha256(&bytes);
        let tx=self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(error)?;
        if let Some((evidence,_))=rebase
            && !appearance_rebase_heads_match(&tx,draft,evidence)?
        {
            return Err("The reviewed current or incoming branch changed. Review again.".into());
        }
        let written=if let Some(expected)=expected_revision{
            tx.execute(
                "UPDATE appearance_branches_v1 SET revision = ?1, journal_sha256 = ?2, journal = ?3
                 WHERE branch = ?4 AND export_sha256 = ?5 AND form_flag = ?6 AND revision = ?7",
                params![draft.revision(),digest,bytes,draft.id(),draft.source().export_sha256,
                    draft.source().form_flag,expected],
            ).map_err(error)?
        }else{
            tx.execute(
                "INSERT OR IGNORE INTO appearance_branches_v1
                 (branch, export_sha256, form_flag, revision, journal_sha256, journal)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![draft.id(),draft.source().export_sha256,draft.source().form_flag,draft.revision(),digest,bytes],
            ).map_err(error)?
        };
        if written!=1{return Err("The local appearance branch already exists or its revision changed.".into())}
        if let Some((evidence,decisions))=rebase {
            let choices=decisions.iter().collect::<Vec<_>>();
            let receipt=serde_json::to_vec(&(evidence,choices)).map_err(error)?;
            tx.execute(
                "INSERT INTO appearance_rebases_v1 (branch,result_revision,evidence,evidence_sha256)
                 VALUES (?1,?2,?3,?4)",
                params![draft.id(),draft.revision(),receipt,sha256(&receipt)],
            ).map_err(error)?;
        }
        if check_database_paths(&self.database)?!=Some(self.identity){
            return Err("The local appearance archive changed filesystem identity.".into())
        }
        tx.commit().map_err(error)
    }

    pub(crate) fn restore_appearance_branch(
        &self, seal:&VerifiedForms, head:&AppearanceHead,
    )->Result<AppearanceDraft> {
        self.check_identity()?;
        let (digest,bytes):(String,Option<Vec<u8>>)=self.conn.query_row(
            "SELECT journal_sha256, CASE WHEN length(journal) BETWEEN 1 AND ?1 THEN journal END
             FROM appearance_branches_v1
             WHERE branch=?2 AND export_sha256=?3 AND form_flag=?4 AND revision=?5",
            params![MAX_ARCHIVE_BYTES as i64,head.id,seal.export_sha256(),head.form_flag,head.revision],
            |row|Ok((row.get(0)?,row.get(1)?)),
        ).optional().map_err(error)?.ok_or("The local appearance branch changed or belongs to another seal.")?;
        let bytes=bytes.ok_or("The local appearance archive exceeds its read budget.")?;
        let draft=seal.restore_appearance_branch(&bytes,&digest).map_err(error)?;
        if draft.id()!=head.id||draft.revision()!=head.revision||draft.source().form_flag!=head.form_flag{
            return Err("The local appearance archive head differs from its recorded identity.".into())
        }
        Ok(draft)
    }

    pub fn heads(&self) -> Result<Vec<StoredHead>> {
        self.check_identity()?;
        let mut statement = self.conn.prepare("
            SELECT r.tab, r.generation, r.source_path, r.origin, r.sim_id, r.label, r.title, r.revision, r.parent
            FROM draft_tabs AS t JOIN draft_revisions AS r USING (tab, generation)
            WHERE t.visible = 1 ORDER BY r.tab
        ").map_err(error)?;
        let rows = statement.query_map([], head_row).map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }

    pub fn history(&self, tab: &str) -> Result<Vec<StoredHead>> {
        self.check_identity()?;
        validate_tab(tab)?;
        let mut statement = self
            .conn
            .prepare(
                "
            SELECT tab, generation, source_path, origin, sim_id, label, title, revision, parent
            FROM draft_revisions WHERE tab = ?1 ORDER BY generation
        ",
            )
            .map_err(error)?;
        let rows = statement.query_map([tab], head_row).map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }

    pub(crate) fn staged(&self, tab: &str, generation: u64) -> Result<Staged> {
        self.check_identity()?;
        validate_tab(tab)?;
        read_staged(&self.conn, tab, i64::try_from(generation).map_err(error)?)
    }

    /// Compare and exchange a single tab's staged review. An empty review
    /// retains its serial until the native revision changes, so a cleared
    /// checkpoint cannot be mistaken for an earlier absent one.
    pub(crate) fn exchange_staged(
        &mut self,
        tab: &str,
        generation: u64,
        expected: &StageVersion,
        checkpoint: Option<&[u8]>,
    ) -> Result<StageVersion> {
        self.check_identity()?;
        validate_tab(tab)?;
        if checkpoint.is_some_and(|raw| raw.is_empty() || raw.len() as u64 > MAX_FILE_BYTES) {
            return Err("Invalid draft checkpoint size".into());
        }
        let generation = i64::try_from(generation).map_err(error)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let current = read_staged(&tx, tab, generation)?;
        if current.version != *expected {
            return Err(
                "Staged fields changed in another editor. Reopen this draft to review them.".into(),
            );
        }
        if current.checkpoint.as_deref() == checkpoint {
            return Ok(current.version);
        }
        let version = StageVersion {
            owner: Some((tab.to_owned(), generation)),
            serial: expected
                .serial
                .checked_add(1)
                .ok_or("Draft checkpoint sequence exhausted")?,
            digest: checkpoint.map(sha256),
        };
        tx.execute(
            "INSERT INTO draft_staged VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(tab) DO UPDATE SET serial = excluded.serial,
            digest = excluded.digest, checkpoint = excluded.checkpoint",
            params![tab, generation, version.serial, version.digest, checkpoint],
        )
        .map_err(error)?;
        if check_database_paths(&self.database)? != Some(self.identity) {
            return Err("The draft archive changed identity during staging".into());
        }
        tx.commit().map_err(error)?;
        Ok(version)
    }

    /// Bind exactly the next native revision write to the reviewed checkpoint.
    /// The revision transaction repeats the comparison before consuming it.
    pub(crate) fn permit_stage_advance(
        &mut self,
        tab: &str,
        generation: u64,
        version: &StageVersion,
    ) -> Result<()> {
        if version.digest.is_none()
            || self.stage_advance.is_some()
            || version
                .owner
                .as_ref()
                .is_none_or(|(owner, version_generation)| {
                    owner != tab || u64::try_from(*version_generation).ok() != Some(generation)
                })
        {
            return Err("A fresh, nonempty staged checkpoint is required for Apply".into());
        }
        self.stage_advance = Some((tab.into(), generation, version.clone()));
        Ok(())
    }

    pub(crate) fn cancel_stage_advance(&mut self) {
        self.stage_advance = None;
    }

    pub fn put(
        &mut self,
        tab: &str,
        expected_generation: u64,
        parent: Option<u64>,
        path: &Path,
        origin: Origin,
        sim_id: u64,
        label: &str,
        title: &str,
        draft: &ProjectDraft,
    ) -> Result<StoredHead> {
        let permitted = self.stage_advance.take();
        self.check_identity()?;
        validate_tab(tab)?;
        if matches!(origin, Origin::Live | Origin::Snapshot) {
            if !path.as_os_str().is_empty() {
                return Err("A Live draft has no Save or Tray source path".into());
            }
        } else {
            check_source_path(path)?;
        }
        let source_path = path
            .to_str()
            .ok_or("The draft source path has no supported text representation")?;
        let old = i64::try_from(expected_generation).map_err(error)?;
        let generation = old
            .checked_add(1)
            .ok_or("Draft history generation exhausted")?;
        let parent_row = parent.map(i64::try_from).transpose().map_err(error)?;
        let identity = self.identity;
        let database = &self.database;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let selected: Option<(i64, bool)> = tx
            .query_row(
                "SELECT generation, visible FROM draft_tabs WHERE tab = ?1",
                [tab],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(error)?;
        if (selected.is_none() && old != 0) || selected.is_some_and(|row| row != (old, true)) {
            return Err("Draft tab was closed or its head changed".into());
        }
        if selected.is_some() {
            let staged = read_staged(&tx, tab, old)?;
            let allowed = permitted
                .as_ref()
                .is_some_and(|(expected_tab, generation, version)| {
                    expected_tab == tab
                        && *generation == expected_generation
                        && *version == staged.version
                });
            if staged.checkpoint.is_some() != allowed || permitted.is_some() && !allowed {
                return Err(
                    "The staged fields must match the review being applied to this draft".into(),
                );
            }
        } else if permitted.is_some() {
            return Err("The staged checkpoint has no existing draft owner".into());
        }
        if let Some(parent_row) = parent_row {
            let found: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM draft_revisions WHERE tab = ?1 AND generation = ?2)",
                params![tab, parent_row], |row| row.get(0),
            ).map_err(error)?;
            if !found || parent_row <= 0 || parent_row > old {
                return Err(
                    "Draft parent does not identify an existing revision of this tab".into(),
                );
            }
        }
        if let Some((old, _)) = selected {
            let current = read_head(&tx, tab, old as u64)?.ok_or("Draft head record is missing")?;
            if current.origin != origin || current.sim_id != sim_id || current.path != path {
                return Err(
                    "A draft tab cannot change its source path, origin, or selected Sim".into(),
                );
            }
            if origin == Origin::Snapshot {
                let previous = read_revision(&tx, &current.revision)?;
                let Source::Snapshot { pinned, .. } = previous.source else {
                    return Err("The archived snapshot has a different source kind".into());
                };
                if draft.snapshot_source() != Some(&pinned) {
                    return Err("A snapshot tab cannot change its captured receipt identity".into());
                }
            }
            if origin == Origin::Live {
                let previous = read_revision(&tx, &current.revision)?;
                let Source::Live { pinned, .. } = previous.source else {
                    return Err("The archived Live head has a different source kind".into());
                };
                if draft.live_source() != Some(&pinned) {
                    return Err("A Live draft tab cannot change its captured history owner".into());
                }
            }
        }
        let draft_record = capture(&tx, origin, sim_id, draft)?;
        let revision = put_object(&tx, &serde_json::to_vec(&draft_record).map_err(error)?)?;
        tx.execute(
            "INSERT INTO draft_revisions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                tab,
                generation,
                source_path,
                origin_value(origin),
                sim_id.to_string(),
                label,
                title,
                revision,
                parent_row
            ],
        )
        .map_err(error)?;
        tx.execute(
            "INSERT INTO draft_tabs VALUES (?1, ?2, 1)
                    ON CONFLICT(tab) DO UPDATE SET generation = excluded.generation",
            params![tab, generation],
        )
        .map_err(error)?;
        tx.execute(
            "DELETE FROM draft_staged WHERE tab = ?1 AND generation = ?2",
            params![tab, old],
        )
        .map_err(error)?;
        if check_database_paths(database)? != Some(identity) {
            return Err("The draft archive changed identity during recording".into());
        }
        tx.commit().map_err(error)?;
        Ok(StoredHead {
            tab: tab.into(),
            generation: generation as u64,
            path: path.into(),
            origin,
            sim_id,
            label: label.into(),
            title: title.into(),
            revision,
            parent,
        })
    }

    pub fn restore(&self, head: &StoredHead) -> Result<ProjectDraft> {
        self.check_identity()?;
        let exact = read_head(&self.conn, &head.tab, head.generation)?
            .ok_or("The requested draft revision is absent")?;
        if exact != *head {
            return Err("The requested draft head differs from the archived identity".into());
        }
        let record = read_revision(&self.conn, &exact.revision)?;
        match (exact.origin, record.source) {
            (
                Origin::Save,
                Source::Save {
                    pinned,
                    originals,
                    current,
                },
            ) => {
                if !pinned.sim_ids.iter().any(|id| id.0 == exact.sim_id) {
                    return Err("The archived save selection does not own the selected Sim".into());
                }
                ProjectDraft::recover_save_revision(
                    pinned,
                    objects(&self.conn, &originals)?,
                    objects(&self.conn, &current)?,
                    record.draft_revision,
                )
                .map_err(error)
            }
            (
                Origin::Tray,
                Source::Tray {
                    directory,
                    manifest,
                    manifest_sha256,
                    originals,
                    current,
                },
            ) => {
                let current = documents(&self.conn, current)?;
                if !owns_tray_sim(&current, exact.sim_id) {
                    return Err("The archived Tray selection does not own the selected Sim".into());
                }
                ProjectDraft::recover_tray_revision(
                    directory,
                    manifest,
                    manifest_sha256,
                    documents(&self.conn, originals)?,
                    current,
                    record.draft_revision,
                )
                .map_err(error)
            }
            (
                Origin::Live,
                Source::Live {
                    pinned,
                    original,
                    current,
                },
            ) => {
                if pinned.sim_id.0 != exact.sim_id || pinned.native_sha256 != original {
                    return Err("The archived Live preimage does not match its captured Sim".into());
                }
                ProjectDraft::recover_live_revision(
                    pinned,
                    get_object(&self.conn, &original)?,
                    get_object(&self.conn, &current)?,
                    record.draft_revision,
                )
                .map_err(error)
            }
            (Origin::Snapshot, Source::Snapshot { pinned, original }) => {
                if record.draft_revision != 0 || pinned.sim_id.0 != exact.sim_id || pinned.native_sha256 != original {
                    return Err("The archived snapshot bytes or identity differ".into());
                }
                ProjectDraft::from_snapshot(pinned, get_object(&self.conn, &original)?).map_err(error)
            }
            _ => Err("The archived draft origin differs from its head".into()),
        }
    }

    pub fn close(&mut self, tab: &str, expected_generation: u64) -> Result<()> {
        self.check_identity()?;
        validate_tab(tab)?;
        let generation = i64::try_from(expected_generation).map_err(error)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        if read_staged(&tx, tab, generation)?.checkpoint.is_some() {
            return Err("Apply or discard the staged fields before closing this tab".into());
        }
        let changed = tx.execute(
            "UPDATE draft_tabs SET visible = 0 WHERE tab = ?1 AND generation = ?2 AND visible = 1",
            params![tab, generation],
        ).map_err(error)?;
        if changed != 1 {
            return Err("Draft tab was closed or its head changed".into());
        }
        tx.commit().map_err(error)
    }
}

fn appearance_rebase_heads_match(conn:&Connection,draft:&AppearanceDraft,evidence:&RebaseEvidence)->Result<bool>{
    if draft.id()!=evidence.current_branch||draft.id()==evidence.incoming_branch{
        return Ok(false)
    }
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM appearance_branches_v1 AS c,appearance_branches_v1 AS i
            WHERE c.branch=?1 AND c.revision=?2 AND c.export_sha256=?3 AND c.form_flag=?4
              AND i.branch=?5 AND i.revision=?6 AND i.export_sha256=c.export_sha256
              AND i.form_flag=c.form_flag AND i.journal_sha256=?7 AND c.journal_sha256=?8
        )",
        params![draft.id(),evidence.current_revision,draft.source().export_sha256,draft.source().form_flag,
            evidence.incoming_branch,evidence.incoming_revision,evidence.incoming_archive_sha256,evidence.current_archive_sha256],
        |row|row.get(0),
    ).map_err(error)
}

fn read_staged(conn: &Connection, tab: &str, generation: i64) -> Result<Staged> {
    type StageRow = (
        i64,
        bool,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
        Option<Vec<u8>>,
    );
    let row: StageRow = conn.query_row(
        "SELECT t.generation, t.visible, s.generation, s.serial, s.digest, length(s.checkpoint),
                CASE WHEN length(s.checkpoint) BETWEEN 1 AND ?2 THEN s.checkpoint END
         FROM draft_tabs t LEFT JOIN draft_staged s USING (tab) WHERE t.tab = ?1",
        params![tab, MAX_FILE_BYTES as i64],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
    ).optional().map_err(error)?.ok_or("The staged checkpoint has no draft owner")?;
    let (head, visible, recorded_generation, serial, digest, length, checkpoint) = row;
    if head != generation || !visible {
        return Err(
            "The staged checkpoint belongs to another draft generation or a closed tab".into(),
        );
    }
    match (recorded_generation, serial, digest, length, checkpoint) {
        (None, None, None, None, None) => Ok(Staged {
            version: StageVersion::default(),
            checkpoint: None,
        }),
        (Some(owner), Some(serial), digest, length, checkpoint)
            if owner == head
                && serial > 0
                && checkpoint.as_ref().map(|bytes| bytes.len() as i64) == length
                && checkpoint.as_deref().map(sha256) == digest =>
        {
            Ok(Staged {
                version: StageVersion {
                    owner: Some((tab.to_owned(), owner)),
                    serial,
                    digest,
                },
                checkpoint,
            })
        }
        _ => Err("The staged checkpoint identity or content digest does not verify".into()),
    }
}

fn validate_tab(tab: &str) -> Result<()> {
    if tab.is_empty() || tab.len() > 256 || tab.chars().any(char::is_control) {
        Err("Invalid draft tab identifier".into())
    } else {
        Ok(())
    }
}

fn origin_value(origin: Origin) -> i64 {
    match origin {
        Origin::Save => 0,
        Origin::Tray => 1,
        Origin::Live => 2,
        Origin::Snapshot => 3,
    }
}

fn read_head(conn: &Connection, tab: &str, generation: u64) -> Result<Option<StoredHead>> {
    let generation = i64::try_from(generation).map_err(error)?;
    conn.query_row(
        "SELECT tab, generation, source_path, origin, sim_id, label, title, revision, parent
         FROM draft_revisions WHERE tab = ?1 AND generation = ?2",
        params![tab, generation],
        head_row,
    )
    .optional()
    .map_err(error)
}

fn head_row(row: &Row<'_>) -> rusqlite::Result<StoredHead> {
    let origin = match row.get::<_, i64>(3)? {
        0 => Origin::Save,
        1 => Origin::Tray,
        2 => Origin::Live,
        3 => Origin::Snapshot,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let id: String = row.get(4)?;
    let sim_id: u64 = id.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
    if sim_id == 0 || sim_id.to_string() != id {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let generation: i64 = row.get(1)?;
    let parent: Option<i64> = row.get(8)?;
    if generation <= 0 || parent.is_some_and(|number| number <= 0 || number >= generation) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let path = PathBuf::from(row.get::<_, String>(2)?);
    if matches!(origin, Origin::Live | Origin::Snapshot) != path.as_os_str().is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(StoredHead {
        tab: row.get(0)?,
        generation: generation as u64,
        path,
        origin,
        sim_id,
        label: row.get(5)?,
        title: row.get(6)?,
        revision: row.get(7)?,
        parent: parent.map(|generation| generation as u64),
    })
}

fn put_object(conn: &Connection, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("Draft archive object exceeds the native file bound".into());
    }
    let digest = sha256(bytes);
    let previous: Option<bool> = conn
        .query_row(
            "SELECT content = ?2 FROM draft_objects WHERE digest = ?1",
            params![digest, bytes],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    match previous {
        Some(true) => {}
        Some(false) => return Err("Archived content differs from its digest identity".into()),
        None => {
            conn.execute(
                "INSERT INTO draft_objects VALUES (?1, ?2)",
                params![digest, bytes],
            )
            .map_err(error)?;
        }
    }
    Ok(digest)
}

fn get_object(conn: &Connection, digest: &str) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = conn.query_row(
        "SELECT content FROM draft_objects WHERE digest = ?1 AND length(content) BETWEEN 1 AND ?2",
        params![digest, MAX_FILE_BYTES as i64], |row| row.get(0),
    ).map_err(error)?;
    if sha256(&bytes) != digest {
        return Err("Archived native bytes failed their digest check".into());
    }
    Ok(bytes)
}

fn read_revision(conn: &Connection, digest: &str) -> Result<DraftRevision> {
    let raw = get_object(conn, digest)?;
    let record: DraftRevision = serde_json::from_slice(&raw).map_err(error)?;
    if record.version != 1 {
        return Err("Unsupported archived draft record".into());
    }
    Ok(record)
}

fn objects(conn: &Connection, ids: &[String]) -> Result<Vec<Vec<u8>>> {
    let mut total = 0;
    ids.iter()
        .map(|digest| {
            let bytes = get_object(conn, digest)?;
            total += bytes.len() as u64;
            if total > MAX_PROJECT_BYTES {
                return Err("Archived payloads exceed the native project bound".into());
            }
            Ok(bytes)
        })
        .collect()
}

fn owns_tray_sim(documents: &[TrayDocument], id: u64) -> bool {
    documents
        .iter()
        .filter_map(|doc| match &doc.summary {
            DocumentSummary::Household(household) => Some(household),
            _ => None,
        })
        .flat_map(|household| &household.sims)
        .filter(|sim| sim.sim_id == Some(id))
        .count()
        == 1
}

fn capture(
    conn: &Connection,
    origin: Origin,
    sim_id: u64,
    draft: &ProjectDraft,
) -> Result<DraftRevision> {
    if sim_id == 0 {
        return Err("The draft requires a selected native Sim".into());
    }
    let source = match origin {
        Origin::Save => {
            let pinned = draft.save_source().ok_or("Expected a Save-backed draft")?;
            check_source_path(&pinned.path)?;
            if !pinned.sim_ids.iter().any(|id| id.0 == sim_id) {
                return Err("The draft selection does not own the selected Sim".into());
            }
            let originals = draft
                .original_save_sims()
                .ok_or("Original Save SimData is absent")?;
            let current = draft.native_sims().map_err(error)?;
            Source::Save {
                pinned: pinned.clone(),
                originals: originals
                    .into_iter()
                    .map(|b| put_object(conn, b))
                    .collect::<Result<_>>()?,
                current: current
                    .into_iter()
                    .map(|b| put_object(conn, b))
                    .collect::<Result<_>>()?,
            }
        }
        Origin::Tray => {
            let project = draft
                .tray_archive_source()
                .ok_or("Expected a Tray-backed draft")?;
            check_source_path(&project.directory)?;
            for file in &project.manifest.files {
                check_source_path(&file.original_path)?;
            }
            if !owns_tray_sim(draft.documents(), sim_id) {
                return Err("The Tray draft does not own the selected Sim".into());
            }
            Source::Tray {
                directory: project.directory.clone(),
                manifest: project.manifest.clone(),
                manifest_sha256: project.manifest_sha256().into(),
                originals: project
                    .documents
                    .iter()
                    .map(|d| put_document(conn, d))
                    .collect::<Result<_>>()?,
                current: draft
                    .documents()
                    .iter()
                    .map(|d| put_document(conn, d))
                    .collect::<Result<_>>()?,
            }
        }
        Origin::Snapshot => {
            let pinned = draft.snapshot_source().ok_or("Expected an immutable native snapshot")?;
            if pinned.sim_id.0 != sim_id || draft.revision() != 0 || draft.is_changed()
                || draft.live_source().is_some() || draft.save_source().is_some() || draft.tray_archive_source().is_some() {
                return Err("A native snapshot cannot carry a write origin or changed revision".into());
            }
            let original = draft.original_snapshot_sim().ok_or("Missing original snapshot bytes")?;
            let bytes = draft.native_sims().map_err(error)?;
            if bytes.as_slice() != [original] || sha256(original) != pinned.native_sha256 {
                return Err("Read-only snapshot bytes changed".into());
            }
            Source::Snapshot { pinned: pinned.clone(), original: put_object(conn, original)? }
        }
        Origin::Live => {
            let pinned = draft
                .live_source()
                .ok_or("Expected an independent Live draft")?;
            if pinned.sim_id.0 != sim_id
                || draft.save_source().is_some()
                || draft.tray_archive_source().is_some()
            {
                return Err("The Live draft source or selected Sim differs".into());
            }
            let original = draft
                .original_live_sim()
                .ok_or("The captured Live preimage is absent")?;
            let current = draft.native_sims().map_err(error)?;
            let [current] = current.as_slice() else {
                return Err("A Live draft must contain exactly one native Sim".into());
            };
            let original = put_object(conn, original)?;
            if original != pinned.native_sha256 {
                return Err("The captured Live preimage differs from its pinned revision".into());
            }
            Source::Live {
                pinned: pinned.clone(),
                original,
                current: put_object(conn, current)?,
            }
        }
    };
    Ok(DraftRevision {
        version: 1,
        draft_revision: draft.revision(),
        source,
    })
}

fn put_document(conn: &Connection, document: &TrayDocument) -> Result<Document> {
    let raw = document.bytes();
    let mut pieces = Vec::new();
    let mut cursor = 0;
    if matches!(document.summary, DocumentSummary::Household(_)) {
        for sim in document.native_sims().map_err(error)? {
            let start = (sim.as_ptr() as usize)
                .checked_sub(raw.as_ptr() as usize)
                .ok_or("Native Tray SimData is outside its owning document")?;
            let end = start
                .checked_add(sim.len())
                .ok_or("Native Tray SimData extent overflow")?;
            if start < cursor || raw.get(start..end) != Some(sim) {
                return Err("Native Tray SimData extents overlap or differ".into());
            }
            if cursor < start {
                pieces.push(put_object(conn, &raw[cursor..start])?);
            }
            pieces.push(put_object(conn, sim)?);
            cursor = end;
        }
    }
    if cursor < raw.len() {
        pieces.push(put_object(conn, &raw[cursor..])?);
    }
    Ok(Document {
        filename: document.filename.clone(),
        sha256: document.sha256.clone(),
        pieces,
    })
}

fn documents(conn: &Connection, records: Vec<Document>) -> Result<Vec<TrayDocument>> {
    let mut total = 0;
    records
        .into_iter()
        .map(|record| {
            let mut raw = Vec::new();
            for digest in record.pieces {
                let piece = get_object(conn, &digest)?;
                total += piece.len() as u64;
                if total > MAX_PROJECT_BYTES
                    || raw.len() as u64 + piece.len() as u64 > MAX_FILE_BYTES
                {
                    return Err("Archived Tray document exceeds its native size bound".into());
                }
                raw.extend_from_slice(&piece);
            }
            let document = TrayDocument::from_bytes(&record.filename, raw).map_err(error)?;
            if document.sha256 != record.sha256 {
                return Err("Archived Tray document failed its exact byte check".into());
            }
            Ok(document)
        })
        .collect()
}

fn check_source_path(path: &Path) -> Result<()> {
    check_path(path)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if linked(&metadata) => {
            return Err("Draft source identity changed to a link or reparse point".into());
        }
        Ok(metadata) if metadata.is_file() => {
            regular_identity(path)?;
        }
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err("The draft source is neither a file nor a directory".into()),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(error(err)),
    }
    Ok(())
}

fn check_path(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err("Expected an absolute archive or source path without parent traversal".into());
    }
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if linked(&meta) => {
                return Err("Draft paths cannot traverse reparse points or symbolic links".into());
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
    }
    Ok(())
}

fn check_database_paths(path: &Path) -> Result<Option<(u64, u64)>> {
    check_path(path)?;
    for name in [
        "draft-history-v1.sqlite3-journal",
        "draft-history-v1.sqlite3-wal",
        "draft-history-v1.sqlite3-shm",
    ] {
        regular_identity(&path.with_file_name(name))?;
    }
    regular_identity(path)
}

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn regular_identity(path: &Path) -> Result<Option<(u64, u64)>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(error(err)),
    };
    if !metadata.is_file() || linked(&metadata) {
        return Err("The draft archive and its journal require ordinary files".into());
    }
    unique_file_identity(path, &metadata).map(Some)
}

#[cfg(unix)]
fn unique_file_identity(_path: &Path, metadata: &fs::Metadata) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    if metadata.nlink() != 1 {
        return Err(
            "Draft archives and source files cannot have shared hard-link identities".into(),
        );
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn unique_file_identity(path: &Path, _metadata: &fs::Metadata) -> Result<(u64, u64)> {
    use std::{
        ffi::c_void,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    #[repr(C)]
    #[derive(Default)]
    struct FileInfo {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        modified: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, information: *mut FileInfo) -> i32;
    }
    let file = fs::OpenOptions::new()
        .access_mode(0x80)
        .share_mode(7)
        .custom_flags(0x0020_0000)
        .open(path)
        .map_err(error)?;
    let mut info = FileInfo::default();
    // An owned handle remains valid for the complete metadata query.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(error(std::io::Error::last_os_error()));
    }
    if info.links != 1 || info.attributes & 0x410 != 0 {
        return Err(
            "Draft archives and source files cannot have shared or reparse identities".into(),
        );
    }
    Ok((
        u64::from(info.volume_serial),
        (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    ))
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::{
        create_project,
        part_edit::NativeSimReplacement,
        saves::{SAVE_GAME_DATA, SaveDocument, SaveId, SaveSelection},
        scan_library,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    const ID: u64 = u64::MAX - 1;

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let parent = std::env::var_os("EXTERNAL_CAS_DRAFT_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.local/draft-history/fixtures")
                });
            fs::create_dir_all(&parent).unwrap();
            let path = fs::canonicalize(parent).unwrap().join(format!(
                "draft-test-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn recovery(&self) -> PathBuf {
            self.0.join("Recovery")
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn native_sim(skin: u8) -> Vec<u8> {
        let mut sim = vec![9];
        sim.extend_from_slice(&ID.to_le_bytes());
        sim.extend_from_slice(&[0x50, skin, 0xda, 0x07, 3, 0, 0xff, 98]); // Opaque field 123.
        sim
    }

    #[test]
    fn snapshot_archive_roundtrip_preserves_bytes_without_owner_authority() {
        let root = TestRoot::new();
        let raw = native_sim(7);
        let source = NativeSnapshotSource { sim_id: SaveId(ID), save_guid: SaveId(11),
            receipt_sha256: "a".repeat(64), native_sha256: sha256(&raw) };
        let draft = ProjectDraft::from_snapshot(source.clone(), raw.clone()).unwrap();
        let head = {
            let mut archive = Archive::open(&root.0).unwrap();
            let head = archive.put("snapshot", 0, None, Path::new(""), Origin::Snapshot,
                ID, "Synthetic", "Original", &draft).unwrap();
            assert!(archive.put("not-live", 0, None, Path::new(""), Origin::Live,
                ID, "Synthetic", "Original", &draft).is_err());
            assert!(archive.put("not-file", 0, None, &root.0.join("fake.save"), Origin::Snapshot,
                ID, "Synthetic", "Original", &draft).is_err());
            head
        };
        let mut archive = Archive::open(&root.0).unwrap();
        let restored = archive.restore(&head).unwrap();
        assert_eq!(restored.snapshot_source(), Some(&source));
        assert_eq!(restored.native_sims().unwrap(), vec![raw.as_slice()]);
        assert!(restored.live_source().is_none() && restored.save_source().is_none());
        assert_eq!(restored.revision(), 0);
        let mut changed = source;
        changed.receipt_sha256 = "b".repeat(64);
        let different = ProjectDraft::from_snapshot(changed, raw).unwrap();
        assert!(archive.put("snapshot", head.generation, Some(head.generation), Path::new(""),
            Origin::Snapshot, ID, "Synthetic", "Other observation", &different).is_err());
        assert_eq!(archive.history("snapshot").unwrap(), vec![head]);
    }

    fn save_bytes(skin: u8) -> Vec<u8> {
        let sim = native_sim(skin);
        let mut payload = vec![0x32, sim.len() as u8];
        payload.extend(sim);
        let mut bytes = vec![0; 96];
        bytes[..4].copy_from_slice(b"DBPF");
        bytes[4] = 2;
        bytes[8] = 1;
        bytes[36] = 1;
        bytes[44] = 32;
        bytes[76] = 0xeb;
        bytes[64..68].copy_from_slice(&(96 + payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&payload);
        for field in [
            0,
            SAVE_GAME_DATA,
            7,
            0,
            3,
            96,
            payload.len() as u32,
            payload.len() as u32,
        ] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        bytes
    }

    fn save_draft(root: &TestRoot) -> (PathBuf, ProjectDraft) {
        let path = root.0.join("source.save");
        fs::write(&path, save_bytes(11)).unwrap();
        let draft = SaveDocument::open(&path)
            .unwrap()
            .import_draft(SaveSelection::Sim(SaveId(ID)))
            .unwrap();
        (path, draft)
    }

    fn edit(draft: &mut ProjectDraft, skin: u8) {
        let previous = sha256(draft.native_sims().unwrap()[0]);
        draft
            .replace_verified_native_sims(
                draft.revision(),
                &[NativeSimReplacement {
                    sim_index: 0,
                    sim_id: ID,
                    expected_sim_sha256: previous,
                    bytes: native_sim(skin),
                }],
            )
            .unwrap();
    }

    fn object_count(archive: &Archive) -> i64 {
        archive
            .conn
            .query_row("SELECT count(*) FROM draft_objects", [], |row| row.get(0))
            .unwrap()
    }

    fn legacy_archive(
        root: &TestRoot,
        path: &Path,
        draft: &ProjectDraft,
        version: u8,
    ) -> StoredHead {
        fs::create_dir_all(root.recovery()).unwrap();
        let conn = Connection::open(root.recovery().join(STORE_NAME)).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        if version == 2 {
            conn.execute_batch(STAGED_SCHEMA).unwrap();
        }
        let snapshot = capture(&conn, Origin::Save, ID, draft).unwrap();
        let revision = put_object(&conn, &serde_json::to_vec(&snapshot).unwrap()).unwrap();
        conn.execute(
            "INSERT INTO draft_revisions VALUES ('a', 1, ?1, 0, ?2, 'A', 'Native', ?3, NULL)",
            params![path.to_str().unwrap(), ID.to_string(), revision],
        )
        .unwrap();
        conn.execute("INSERT INTO draft_tabs VALUES ('a', 1, 1)", [])
            .unwrap();
        if version == 2 {
            conn.execute(
                "INSERT INTO draft_staged VALUES ('a', 1, 7, ?1, ?2)",
                params![sha256(b"retained review"), b"retained review".as_slice()],
            )
            .unwrap();
        }
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        conn.pragma_update(None, "user_version", version).unwrap();
        read_head(&conn, "a", 1).unwrap().unwrap()
    }

    #[test]
    fn v1_archive_migrates_without_rewriting_native_history() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let head = legacy_archive(&root, &path, &draft, 1);
        let archive = Archive::open(&root.recovery()).unwrap();
        assert_eq!(archive.heads().unwrap(), vec![head.clone()]);
        assert_eq!(
            archive.restore(&head).unwrap().native_sims().unwrap(),
            draft.native_sims().unwrap()
        );
        assert_eq!(
            archive.staged("a", 1).unwrap().version,
            StageVersion::default()
        );
        assert_eq!(object_count(&archive), 2);
    }

    #[test]
    fn v2_archive_retains_staged_reviews_and_revision_pins_when_live_is_added() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let head = legacy_archive(&root, &path, &draft, 2);
        let archive = Archive::open(&root.recovery()).unwrap();
        assert_eq!(archive.heads().unwrap(), vec![head.clone()]);
        assert_eq!(archive.history("a").unwrap(), vec![head.clone()]);
        assert_eq!(
            archive.restore(&head).unwrap().native_sims().unwrap(),
            draft.native_sims().unwrap()
        );
        let stage = archive.staged("a", 1).unwrap();
        assert_eq!(stage.version.serial, 7);
        assert_eq!(
            stage.checkpoint.as_deref(),
            Some(b"retained review".as_slice())
        );
        assert_eq!(object_count(&archive), 2);
        assert!(
            archive
                .conn
                .pragma_query_value::<bool, _>(None, "foreign_keys", |row| row.get(0))
                .unwrap()
        );
    }

    #[test]
    fn migration_preserves_unexpected_legacy_revision_gates_by_refusing_the_upgrade() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        legacy_archive(&root, &path, &draft, 2);
        let database = root.recovery().join(STORE_NAME);
        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER retained_gate BEFORE DELETE ON draft_revisions
            BEGIN SELECT RAISE(ABORT, 'keep historical revisions'); END;",
        )
        .unwrap();
        drop(conn);
        let before = fs::read(&database).unwrap();
        assert!(Archive::open(&root.recovery()).is_err());
        assert_eq!(fs::read(database).unwrap(), before);
    }

    fn live_draft() -> (LiveDraftSource, ProjectDraft) {
        let original = native_sim(11);
        let source = LiveDraftSource {
            sim_id: SaveId(ID),
            save_guid: SaveId(71),
            history_lane: format!("71:0:{ID}:1:runtime-42:full-appearance-v1"),
            history_node: "1".repeat(32),
            native_sha256: sha256(&original),
        };
        let draft = ProjectDraft::from_live(source.clone(), original).unwrap();
        (source, draft)
    }

    #[test]
    fn live_archive_rebinds_no_save_path_and_recovers_exact_history_and_stage() {
        let root = TestRoot::new();
        let (source, mut draft) = live_draft();
        let path = Path::new("");
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let first = archive
            .put(
                "live",
                0,
                None,
                path,
                Origin::Live,
                ID,
                "Fixture",
                "Captured",
                &draft,
            )
            .unwrap();
        let duplicate = archive
            .put(
                "same",
                0,
                None,
                path,
                Origin::Live,
                ID,
                "Fixture",
                "Captured",
                &draft,
            )
            .unwrap();
        assert_eq!(duplicate.revision, first.revision);
        assert!(first.path.as_os_str().is_empty());
        assert_eq!(object_count(&archive), 2);
        assert!(
            archive
                .put(
                    "bad",
                    0,
                    None,
                    &root.0.join("forged.save"),
                    Origin::Live,
                    ID,
                    "",
                    "",
                    &draft
                )
                .is_err()
        );
        assert!(
            archive
                .put(
                    "bad",
                    0,
                    None,
                    &root.0.join("forged.save"),
                    Origin::Save,
                    ID,
                    "",
                    "",
                    &draft
                )
                .is_err()
        );
        let stage = archive
            .exchange_staged("live", 1, &StageVersion::default(), Some(b"fixture review"))
            .unwrap();
        drop(archive);

        let mut archive = Archive::open(&root.recovery()).unwrap();
        let record = archive.staged("live", 1).unwrap();
        assert_eq!(record.version, stage);
        assert_eq!(
            record.checkpoint.as_deref(),
            Some(b"fixture review".as_slice())
        );
        edit(&mut draft, 25);
        assert!(
            archive
                .put(
                    "live",
                    1,
                    Some(1),
                    path,
                    Origin::Live,
                    ID,
                    "",
                    "Pending",
                    &draft
                )
                .is_err()
        );
        let other = ProjectDraft::from_live(
            LiveDraftSource {
                history_node: "2".repeat(32),
                ..source.clone()
            },
            native_sim(11),
        )
        .unwrap();
        archive.permit_stage_advance("live", 1, &stage).unwrap();
        assert!(
            archive
                .put(
                    "live",
                    1,
                    Some(1),
                    path,
                    Origin::Live,
                    ID,
                    "",
                    "Wrong history",
                    &other
                )
                .is_err()
        );
        assert_eq!(archive.staged("live", 1).unwrap().version, stage);
        archive.permit_stage_advance("live", 1, &stage).unwrap();
        let applied = archive
            .put(
                "live",
                1,
                Some(1),
                path,
                Origin::Live,
                ID,
                "Fixture",
                "Edited",
                &draft,
            )
            .unwrap();
        assert!(archive.staged("live", 2).unwrap().checkpoint.is_none());
        assert_eq!(
            archive.history("live").unwrap(),
            vec![first.clone(), applied.clone()]
        );
        let restored = archive.restore(&applied).unwrap();
        assert_eq!(restored.live_source(), Some(&source));
        assert!(restored.save_source().is_none());
        assert!(restored.tray_archive_source().is_none());
        assert_eq!(restored.revision(), 1);
        assert_eq!(restored.native_sims().unwrap()[0], native_sim(25));
        assert_eq!(restored.original_live_sim().unwrap(), native_sim(11));
        assert_eq!(
            archive.restore(&first).unwrap().native_sims().unwrap()[0],
            native_sim(11)
        );
        assert_eq!(object_count(&archive), 4);
        let attempted_save = root.0.join("attempted.save");
        assert!(
            restored
                .publish_save(&attempted_save, restored.revision())
                .is_err()
        );
        assert!(!attempted_save.exists());
    }

    #[test]
    #[ignore = "requires the authorized private Apex native receipt"]
    fn actual_accepted_live_receipt_reopens_as_an_independent_archive() {
        #[derive(Deserialize)]
        struct Reply {
            result: Receipt,
        }
        #[derive(Deserialize)]
        struct Receipt {
            sim_id: SaveId,
            save_guid: SaveId,
            history_lane: String,
            history_node: String,
            native_sha256: String,
            native_base64: String,
            native_bytes: usize,
        }
        let private = std::env::var_os("EXTERNAL_CAS_LIVE_ARCHIVE_FIXTURE")
            .expect("Set EXTERNAL_CAS_LIVE_ARCHIVE_FIXTURE to the authorized receipt");
        let Receipt {
            sim_id,
            save_guid,
            history_lane,
            history_node,
            native_sha256,
            native_base64,
            native_bytes,
        } = serde_json::from_slice::<Reply>(&fs::read(private).unwrap())
            .unwrap()
            .result;
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut native = Vec::with_capacity(native_bytes);
        let mut bits = 0;
        let mut buffer = 0u32;
        for ch in native_base64.trim_end_matches('=').bytes() {
            let value = alphabet
                .iter()
                .position(|b| *b == ch)
                .expect("invalid fixture encoding");
            buffer = (buffer << 6) | value as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                native.push((buffer >> bits) as u8);
            }
        }
        assert_eq!(native.len(), native_bytes);
        assert!(sha256(&native) == native_sha256);
        let pinned = LiveDraftSource {
            sim_id,
            save_guid,
            history_lane,
            history_node,
            native_sha256,
        };
        let draft = ProjectDraft::from_live(pinned.clone(), native).unwrap();
        let root = TestRoot::new();
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let head = archive
            .put(
                "private",
                0,
                None,
                Path::new(""),
                Origin::Live,
                sim_id.0,
                "Live Sim",
                "Captured",
                &draft,
            )
            .unwrap();
        archive
            .exchange_staged(
                "private",
                1,
                &StageVersion::default(),
                Some(b"private review checkpoint"),
            )
            .unwrap();
        drop(archive);
        let archive = Archive::open(&root.recovery()).unwrap();
        let copy = archive.restore(&head).unwrap();
        assert!(copy.live_source() == Some(&pinned));
        assert!(copy.save_source().is_none());
        assert!(copy.tray_archive_source().is_none());
        assert!(copy.native_sims().unwrap() == draft.native_sims().unwrap());
        assert!(copy.original_live_sim() == draft.original_live_sim());
        assert_eq!(
            archive.staged("private", 1).unwrap().checkpoint.as_deref(),
            Some(b"private review checkpoint".as_slice())
        );
    }

    #[test]
    fn staging_compare_exchange_blocks_aba_and_clears_only_with_the_native_commit() {
        let root = TestRoot::new();
        let (path, mut draft) = save_draft(&root);
        let mut writer = Archive::open(&root.recovery()).unwrap();
        let mut other = Archive::open(&root.recovery()).unwrap();
        writer
            .put(
                "a",
                0,
                None,
                &path,
                Origin::Save,
                ID,
                "A",
                "Initial",
                &draft,
            )
            .unwrap();
        let absent = writer.staged("a", 1).unwrap().version;
        assert!(writer.staged("missing", 1).is_err());
        assert!(
            writer
                .exchange_staged("a", 2, &absent, Some(b"stale"))
                .is_err()
        );
        let first = writer
            .exchange_staged("a", 1, &absent, Some(b"first"))
            .unwrap();
        assert!(
            other
                .exchange_staged("a", 1, &absent, Some(b"newer"))
                .is_err()
        );
        let cleared = writer.exchange_staged("a", 1, &first, None).unwrap();
        assert!(
            other
                .exchange_staged("a", 1, &absent, Some(b"aba"))
                .is_err()
        );
        let latest = other
            .exchange_staged("a", 1, &cleared, Some(b"latest"))
            .unwrap();
        assert_eq!(
            writer.staged("a", 1).unwrap().checkpoint.as_deref(),
            Some(&b"latest"[..])
        );
        assert!(writer.close("a", 1).is_err());
        edit(&mut draft, 21);
        let advance = |archive: &mut Archive| {
            archive.put(
                "a",
                1,
                Some(1),
                &path,
                Origin::Save,
                ID,
                "A",
                "Applied",
                &draft,
            )
        };
        assert!(advance(&mut writer).is_err());
        writer.permit_stage_advance("a", 1, &first).unwrap();
        assert!(advance(&mut writer).is_err());
        writer
            .conn
            .execute_batch(
                "CREATE TRIGGER hold_stage BEFORE DELETE ON draft_staged BEGIN
             SELECT RAISE(ABORT, 'test staged cleanup failure'); END;",
            )
            .unwrap();
        writer.permit_stage_advance("a", 1, &latest).unwrap();
        assert!(advance(&mut writer).is_err());
        assert_eq!(writer.heads().unwrap()[0].generation, 1);
        assert_eq!(other.staged("a", 1).unwrap().version, latest);
        writer
            .conn
            .execute_batch("DROP TRIGGER hold_stage;")
            .unwrap();
        writer.permit_stage_advance("a", 1, &latest).unwrap();
        assert_eq!(advance(&mut writer).unwrap().generation, 2);
        drop(writer);
        let reopened = Archive::open(&root.recovery()).unwrap();
        assert!(reopened.staged("a", 1).is_err());
        assert!(reopened.staged("a", 2).unwrap().checkpoint.is_none());
        assert_eq!(reopened.history("a").unwrap().len(), 2);
    }

    #[test]
    fn altered_stage_payload_is_refused_before_a_read_or_new_revision() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        archive
            .put(
                "a",
                0,
                None,
                &path,
                Origin::Save,
                ID,
                "A",
                "Initial",
                &draft,
            )
            .unwrap();
        let old = archive
            .exchange_staged("a", 1, &StageVersion::default(), Some(b"intact"))
            .unwrap();
        archive
            .conn
            .execute(
                "UPDATE draft_staged SET checkpoint=?1 WHERE tab='a'",
                [b"edited"],
            )
            .unwrap();
        assert!(archive.staged("a", 1).err().unwrap().contains("digest"));
        archive.permit_stage_advance("a", 1, &old).unwrap();
        assert!(
            archive
                .put(
                    "a",
                    1,
                    Some(1),
                    &path,
                    Origin::Save,
                    ID,
                    "A",
                    "Apply",
                    &draft
                )
                .is_err()
        );
        assert_eq!(archive.heads().unwrap()[0].generation, 1);
    }

    #[test]
    fn identical_checkpoint_bytes_do_not_share_tab_authority() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let versions: Vec<_> = ["left", "right"]
            .into_iter()
            .map(|tab| {
                archive
                    .put(
                        tab,
                        0,
                        None,
                        &path,
                        Origin::Save,
                        ID,
                        "Fixture",
                        "Original",
                        &draft,
                    )
                    .unwrap();
                archive
                    .exchange_staged(tab, 1, &StageVersion::default(), Some(b"same"))
                    .unwrap()
            })
            .collect();
        assert_ne!(versions[0], versions[1]);
        assert!(
            archive
                .exchange_staged("left", 1, &versions[1], None)
                .is_err()
        );
        assert!(
            archive
                .permit_stage_advance("left", 1, &versions[1])
                .is_err()
        );
        assert_eq!(archive.staged("left", 1).unwrap().version, versions[0]);
    }

    #[test]
    fn save_drafts_reopen_exactly_and_keep_the_source_conflict() {
        let root = TestRoot::new();
        let (path, mut draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let initial = archive
            .put(
                "one",
                0,
                None,
                &path,
                Origin::Save,
                ID,
                "Test",
                "Sim",
                &draft,
            )
            .unwrap();
        assert_eq!(object_count(&archive), 2); // One SimData object plus the manifest.
        edit(&mut draft, 22);
        let edited = archive
            .put(
                "one",
                1,
                Some(initial.generation),
                &path,
                Origin::Save,
                ID,
                "Test",
                "Sim",
                &draft,
            )
            .unwrap();
        assert_eq!(edited.generation, 2);
        assert_eq!(archive.heads().unwrap(), vec![edited.clone()]);
        assert_eq!(object_count(&archive), 4);
        let recovered = archive.restore(&edited).unwrap();
        assert!(recovered.publish_save(&path, recovered.revision()).is_err());
        let copy = root.0.join("verified-copy.save");
        recovered.publish_save(&copy, recovered.revision()).unwrap();
        assert_eq!(
            SaveDocument::open(&copy)
                .unwrap()
                .native_sim(SaveId(ID))
                .unwrap(),
            native_sim(22)
        );
        assert_eq!(fs::read(&path).unwrap(), save_bytes(11));
        drop(archive);

        fs::write(&path, save_bytes(33)).unwrap();
        let archive = Archive::open(&root.recovery()).unwrap();
        let restored = archive.restore(&edited).unwrap();
        assert_eq!(restored.revision(), 1);
        assert_eq!(
            restored.native_sims().unwrap(),
            vec![native_sim(22).as_slice()]
        );
        assert_eq!(
            restored.original_save_sims().unwrap(),
            vec![native_sim(11).as_slice()]
        );
        assert_eq!(
            archive.restore(&initial).unwrap().native_sims().unwrap(),
            vec![native_sim(11).as_slice()]
        );
        let output = root.0.join("new.save");
        let conflict = restored
            .publish_save(&output, restored.revision())
            .unwrap_err()
            .to_string();
        assert!(conflict.contains("revision changed"));
        assert_eq!(fs::read(&path).unwrap(), save_bytes(33));
        assert!(!output.exists());
        fs::remove_file(&path).unwrap();
        assert!(archive.restore(&edited).is_ok());
    }

    #[test]
    fn repeated_native_objects_are_globally_shared_and_tab_changes_are_atomic() {
        let root = TestRoot::new();
        let (path, mut draft) = save_draft(&root);
        let mut first = Archive::open(&root.recovery()).unwrap();
        let mut other = Archive::open(&root.recovery()).unwrap();
        let a = first
            .put("a", 0, None, &path, Origin::Save, ID, "A", "first", &draft)
            .unwrap();
        let b = first
            .put("b", 0, None, &path, Origin::Save, ID, "B", "second", &draft)
            .unwrap();
        assert_eq!(a.revision, b.revision);
        assert_eq!(object_count(&first), 2);
        edit(&mut draft, 22);
        let latest = first
            .put(
                "a",
                1,
                Some(1),
                &path,
                Origin::Save,
                ID,
                "A",
                "first",
                &draft,
            )
            .unwrap();
        assert!(
            other
                .put(
                    "a",
                    1,
                    Some(1),
                    &path,
                    Origin::Save,
                    ID,
                    "A",
                    "stale",
                    &draft
                )
                .is_err()
        );
        assert!(
            other
                .put(
                    "b",
                    1,
                    Some(2),
                    &path,
                    Origin::Save,
                    ID,
                    "B",
                    "foreign parent",
                    &draft
                )
                .is_err()
        );
        assert!(other.close("a", 1).is_err());
        let original = first.restore(&a).unwrap();
        let branch = other
            .put(
                "a",
                2,
                Some(1),
                &path,
                Origin::Save,
                ID,
                "A",
                "branch",
                &original,
            )
            .unwrap();
        assert_eq!(branch.generation, 3);
        assert_eq!(branch.parent, Some(1));
        assert_eq!(branch.revision, a.revision);
        assert_eq!(object_count(&first), 4);
        assert!(first.close("a", latest.generation).is_err());
        other.close("a", branch.generation).unwrap();
        assert_eq!(first.heads().unwrap(), vec![b]);
        assert_eq!(first.history("a").unwrap(), vec![a, latest.clone(), branch]);
        assert!(first.restore(&latest).is_ok());
        assert!(
            first
                .put(
                    "a",
                    3,
                    Some(3),
                    &path,
                    Origin::Save,
                    ID,
                    "A",
                    "closed",
                    &draft
                )
                .is_err()
        );
    }

    #[test]
    fn revision_publish_failure_retains_the_exact_last_head_and_objects() {
        let root = TestRoot::new();
        let (path, mut draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let old = archive
            .put("a", 0, None, &path, Origin::Save, ID, "A", "first", &draft)
            .unwrap();
        archive
            .conn
            .execute_batch(
                "CREATE TRIGGER abort_fixture BEFORE UPDATE ON draft_tabs BEGIN
             SELECT RAISE(ABORT, 'test head write interruption'); END;",
            )
            .unwrap();
        edit(&mut draft, 24);
        assert!(
            archive
                .put("a", 1, Some(1), &path, Origin::Save, ID, "A", "new", &draft)
                .is_err()
        );
        drop(archive);
        let archive = Archive::open(&root.recovery()).unwrap();
        assert_eq!(archive.heads().unwrap(), vec![old]);
        assert_eq!(object_count(&archive), 2);
    }

    #[test]
    fn corrupt_bytes_and_forged_head_never_restore() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let head = archive
            .put("a", 0, None, &path, Origin::Save, ID, "A", "first", &draft)
            .unwrap();
        let mut forged = head.clone();
        forged.path = root.0.join("another.save");
        assert!(archive.restore(&forged).is_err());
        archive
            .conn
            .execute(
                "UPDATE draft_objects SET content=?1 WHERE digest=?2",
                params![native_sim(99), sha256(&native_sim(11))],
            )
            .unwrap();
        assert!(archive.restore(&head).unwrap_err().contains("digest"));
        assert!(
            archive
                .put(
                    "a",
                    1,
                    Some(1),
                    &path,
                    Origin::Save,
                    ID,
                    "A",
                    "retry",
                    &draft
                )
                .is_err()
        );
        assert_eq!(archive.heads().unwrap(), vec![head]);
    }

    #[test]
    fn tray_keeps_exact_documents_native_sims_and_rejects_drifted_publication() {
        let root = TestRoot::new();
        let source = root.0.join("TrayFixture");
        fs::create_dir(&source).unwrap();
        let metadata = [0, 0, 0, 0, 2, 0, 0, 0, 8, 77];
        let household = [
            1, 0, 0, 0, 41, 0, 0, 0, 10, 35, 8, 42, 50, 31, 9, 1, 0, 0, 0, 0, 0, 0, 0, 170, 1, 19,
            10, 17, 8, 1, 42, 9, 9, 11, 0, 0, 0, 0, 0, 0, 0, 58, 2, 8, 8,
        ];
        let original = source.join("0x00000000!0x000000000000004d.householdbinary");
        fs::write(&original, household).unwrap();
        fs::write(
            source.join("0x00000000!0x000000000000004d.trayitem"),
            metadata,
        )
        .unwrap();
        let project = create_project(
            &scan_library(&source).unwrap().groups[0],
            &root.0.join("project"),
        )
        .unwrap();
        let mut draft = ProjectDraft::from_project(&project).unwrap();
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let base = archive
            .put(
                "tray",
                0,
                None,
                &project.directory,
                Origin::Tray,
                1,
                "T",
                "Sim",
                &draft,
            )
            .unwrap();
        let objects = object_count(&archive);
        let slot = draft.slots().unwrap().remove(0);
        draft.apply_slot(0, &slot, 29, slot.body_type).unwrap();
        let edited = archive
            .put(
                "tray",
                1,
                Some(base.generation),
                &project.directory,
                Origin::Tray,
                1,
                "T",
                "Sim",
                &draft,
            )
            .unwrap();
        assert_eq!(object_count(&archive), objects + 2); // Changed SimData and manifest only.
        fs::write(&original, b"drifted original").unwrap();
        let restored = archive.restore(&edited).unwrap();
        assert_eq!(restored.revision(), 1);
        assert_eq!(
            restored.native_sims().unwrap(),
            draft.native_sims().unwrap()
        );
        assert!(
            restored
                .documents()
                .iter()
                .zip(draft.documents())
                .all(|(a, b)| a.bytes() == b.bytes())
        );
        let output = root.0.join("new-project");
        assert!(
            restored
                .save_as(&output)
                .unwrap_err()
                .to_string()
                .contains("Original Tray source changed")
        );
        assert!(!output.exists());
    }

    #[test]
    fn rejects_shared_database_journal_and_source_identities() {
        let root = TestRoot::new();
        let (path, draft) = save_draft(&root);
        let mut archive = Archive::open(&root.recovery()).unwrap();
        let source_alias = root.0.join("source-alias.save");
        fs::hard_link(&path, &source_alias).unwrap();
        assert!(
            archive
                .put("a", 0, None, &path, Origin::Save, ID, "", "", &draft)
                .is_err()
        );
        fs::remove_file(&source_alias).unwrap();
        let shared_db = root.0.join("shared.db");
        fs::hard_link(&archive.database, &shared_db).unwrap();
        assert!(archive.heads().is_err());
        assert!(Archive::open(&root.recovery()).is_err());
        fs::remove_file(&shared_db).unwrap();
        let shared_journal = archive
            .database
            .with_file_name("draft-history-v1.sqlite3-journal");
        fs::hard_link(&path, &shared_journal).unwrap();
        assert!(archive.heads().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_any_symlink_in_the_archive_path() {
        let root = TestRoot::new();
        let real = root.0.join("real");
        fs::create_dir(&real).unwrap();
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(Archive::open(&link.join("Recovery")).is_err());
        assert!(!real.join("Recovery").exists());
    }
}
