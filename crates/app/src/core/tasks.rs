//! The client's side of the boards of tasks: a server's "Tarefas"
//! channels, as Microsoft Planner has them in Teams. What each column and
//! task says is sealed with the board's key (e2e/tasks.rs); the server
//! keeps the envelopes, their order and who changed them
//! (worker/src/tasks.rs).
//!
//! A board loads when it opens: its key first, made by the first editor
//! who opens it (with its first column), passed on to the readers who lack
//! it, and made anew, with everything sealed again, once someone who had
//! it no longer reads the board. An edit shows at once and goes in the
//! background, one at a time per item; edited meanwhile by someone else,
//! the two are merged field by field (`merge`) and sent again.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Core, Modal, Msg, View};
use crate::e2e::tasks::{self as sealed, At, ItemBody, KeyCopy, Opened};
use crate::e2e::{Allowed, E2e, Need, State};
use crate::model::*;
use crate::net::{Api, Req};
use crate::prefs::NotifyLevel;
use crate::sounds::Cue;
use crate::{t, tf};

/// An edit typed in a task's window goes this long after the typing stops.
pub const SAVE_AFTER: Duration = Duration::from_millis(800);

/// Items sealed again in one request, and the bytes they may take (the
/// server reads at most 1 MiB).
const RESEAL_ITEMS: usize = 200;
const RESEAL_BYTES: usize = 700_000;

/// Items kept while their key or their author's identity is fetched, to
/// say whether they assign me something (a board not open here).
const WAITING_MAX: usize = 64;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What an item of a board is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Bucket,
    Task,
    /// The board's settings (the names of its labels).
    Board,
}

impl ItemKind {
    pub fn wire(self) -> &'static str {
        match self {
            ItemKind::Bucket => "bucket",
            ItemKind::Task => "task",
            ItemKind::Board => "board",
        }
    }

    fn from_wire(s: &str) -> Option<ItemKind> {
        match s {
            "bucket" => Some(ItemKind::Bucket),
            "task" => Some(ItemKind::Task),
            "board" => Some(ItemKind::Board),
            _ => None,
        }
    }
}

/// The id of the board's settings, the one item with a fixed id.
pub const SETTINGS: &str = "board";

/// How an item came out of its envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemSeal {
    Open,
    /// Its key, or its author's identity, has not come yet.
    Locked,
    Refused(&'static str),
}

/// A column, a task or the settings, as this app knows it.
#[derive(Clone, Debug)]
pub struct TaskItem {
    pub id: String,
    pub kind: ItemKind,
    pub parent: String,
    pub position: f64,
    /// Its version on the server; 0 while it is on its way there.
    pub rev: i64,
    pub env: Value,
    pub body: ItemBody,
    pub seal: ItemSeal,
    pub created: i64,
    pub created_by: i64,
    pub updated: i64,
    pub updated_by: i64,
}

/// An item as the server sends it.
#[derive(Clone, Debug, Deserialize)]
pub struct Wire {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub parent: String,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub rev: i64,
    #[serde(default)]
    pub e2e: Value,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub created_by: i64,
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub updated_by: i64,
}

impl Wire {
    fn at(&self, cid: i64) -> At<'_> {
        At {
            cid,
            iid: &self.id,
            kind: &self.kind,
            rev: self.rev,
        }
    }
}

/// What a board is shown by: its columns, or the tasks' progress,
/// priority, due date or people.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Group {
    #[default]
    Bucket,
    Progress,
    Priority,
    Due,
    Assignee,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::Bucket,
        Group::Progress,
        Group::Priority,
        Group::Due,
        Group::Assignee,
    ];

    /// Its name in the tests (smoke.rs `agrupar:`).
    pub fn key(self) -> &'static str {
        match self {
            Group::Bucket => "coluna",
            Group::Progress => "progresso",
            Group::Priority => "prioridade",
            Group::Due => "prazo",
            Group::Assignee => "responsavel",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Group::Bucket => t!("tasks.group_bucket"),
            Group::Progress => t!("tasks.group_progress"),
            Group::Priority => t!("tasks.group_priority"),
            Group::Due => t!("tasks.group_due"),
            Group::Assignee => t!("tasks.group_assignee"),
        }
    }
}

/// What the board's screen keeps between frames.
#[derive(Default)]
pub struct BoardUi {
    pub group: Group,
    /// "Atribuídas a mim": only the tasks assigned to me.
    pub mine: bool,
    /// The groups whose done tasks are on show.
    pub show_done: HashSet<String>,
    /// The task being written at the top of a column: its column, its
    /// title.
    pub adding: Option<(String, String)>,
    /// The column being written at the end.
    pub new_bucket: Option<String>,
    /// A column being renamed: its id, the name typed.
    pub renaming: Option<(String, String)>,
    /// The field just opened takes the keyboard.
    pub focus: bool,
}

/// One board, as this app has it.
pub struct Board {
    pub cid: i64,
    pub loading: bool,
    /// Asked for again while it loaded.
    again: bool,
    /// Came at least once.
    pub loaded: bool,
    /// What it came with may be old (the connection dropped meanwhile).
    pub stale: bool,
    pub error: Option<String>,
    /// The id of its key in use (base64), None before the first.
    pub kid: Option<String>,
    pub items: HashMap<String, TaskItem>,
    pub readers: Vec<i64>,
    pub holders: Vec<i64>,
    /// Whether I may change it.
    pub edit: bool,
    /// Edits on their way, by item: the edit's number and the item as it
    /// will be, shown meanwhile.
    pub local: HashMap<String, (u64, ItemBody)>,
    /// Saves under way, by item: the number of the edit each carries.
    saving: HashMap<String, u64>,
    /// Saves to start again once the board has its new key.
    retry: HashSet<String>,
    /// New items moved before the server had them: where they go once it
    /// does (the column, and the item they go before).
    early_moves: HashMap<String, (String, Option<String>)>,
    pub ui: BoardUi,
}

impl Board {
    fn new(cid: i64) -> Board {
        Board {
            cid,
            loading: false,
            again: false,
            loaded: false,
            stale: false,
            error: None,
            kid: None,
            items: HashMap::new(),
            readers: Vec::new(),
            holders: Vec::new(),
            edit: false,
            local: HashMap::new(),
            saving: HashMap::new(),
            retry: HashSet::new(),
            early_moves: HashMap::new(),
            ui: BoardUi::default(),
        }
    }

    /// What an item shows now: the edit on its way, or what the server has
    /// (None for one that does not open).
    pub fn shown(&self, iid: &str) -> Option<&ItemBody> {
        if let Some((_, b)) = self.local.get(iid) {
            return Some(b);
        }
        self.items
            .get(iid)
            .filter(|i| i.seal == ItemSeal::Open)
            .map(|i| &i.body)
    }

    fn sorted(mut list: Vec<&TaskItem>) -> Vec<&TaskItem> {
        list.sort_by(|a, b| a.position.total_cmp(&b.position).then(a.id.cmp(&b.id)));
        list
    }

    /// The columns, in order.
    pub fn buckets(&self) -> Vec<&TaskItem> {
        Self::sorted(
            self.items
                .values()
                .filter(|i| i.kind == ItemKind::Bucket)
                .collect(),
        )
    }

    /// The tasks of a column, in order.
    pub fn tasks_in(&self, bucket: &str) -> Vec<&TaskItem> {
        Self::sorted(
            self.items
                .values()
                .filter(|i| i.kind == ItemKind::Task && i.parent == bucket)
                .collect(),
        )
    }

    /// Every task, column by column.
    pub fn tasks(&self) -> Vec<&TaskItem> {
        self.buckets()
            .into_iter()
            .flat_map(|b| self.tasks_in(&b.id))
            .collect()
    }

    /// The labels' names, as the settings say (25, "" for none).
    pub fn label_names(&self) -> Vec<String> {
        let mut names = self
            .shown(SETTINGS)
            .map(|b| b.ln.clone())
            .unwrap_or_default();
        names.resize(sealed::LABELS, String::new());
        names
    }

    /// Whether the board has a key and this PC holds it.
    pub fn readable(&self, e2e: &E2e) -> bool {
        self.kid
            .as_deref()
            .is_some_and(|k| e2e.has_board_key(self.cid, k))
    }

    /// Where a new item of `kind` goes in `parent` until the server says:
    /// a task at the top of its column, a column at the end.
    fn new_position(&self, kind: ItemKind, parent: &str) -> f64 {
        let siblings = self
            .items
            .values()
            .filter(|i| i.kind == kind && i.parent == parent)
            .map(|i| i.position);
        match kind {
            ItemKind::Task => siblings.fold(f64::INFINITY, f64::min).min(1.0) - 1.0,
            _ => siblings.fold(f64::NEG_INFINITY, f64::max).max(-1.0) + 1.0,
        }
    }

    /// Takes an item the server sent, opened already (`opened`): an older
    /// version than the one here only moves it. Returns whether it is new
    /// or changed.
    fn take(&mut self, w: Wire, opened: Opened) -> bool {
        let Some(kind) = ItemKind::from_wire(&w.kind) else {
            return false;
        };
        if let Some(have) = self.items.get_mut(&w.id)
            && have.rev >= w.rev
            && !(have.rev == w.rev && have.seal != ItemSeal::Open)
        {
            have.parent = w.parent;
            have.position = w.position;
            return false;
        }
        let (body, seal) = match opened {
            Opened::Open(b) => (*b, ItemSeal::Open),
            Opened::NoKey | Opened::NeedUser(_) => (ItemBody::default(), ItemSeal::Locked),
            Opened::Refused(why) => {
                crate::logln!(
                    "tarefas: o item {} do quadro {} recusado: {why}",
                    w.id,
                    self.cid
                );
                (ItemBody::default(), ItemSeal::Refused(why))
            }
        };
        self.items.insert(
            w.id.clone(),
            TaskItem {
                id: w.id,
                kind,
                parent: w.parent,
                position: w.position,
                rev: w.rev,
                env: w.e2e,
                body,
                seal,
                created: w.created,
                created_by: w.created_by,
                updated: w.updated,
                updated_by: w.updated_by,
            },
        );
        true
    }

    /// An item and what hangs on it (a column's tasks), gone.
    fn remove(&mut self, iid: &str) {
        let mut gone = vec![iid.to_owned()];
        if self
            .items
            .get(iid)
            .is_some_and(|i| i.kind == ItemKind::Bucket)
        {
            gone.extend(
                self.items
                    .values()
                    .filter(|i| i.kind == ItemKind::Task && i.parent == iid)
                    .map(|i| i.id.clone()),
            );
        }
        for id in gone {
            self.items.remove(&id);
            self.local.remove(&id);
        }
    }
}

/// A board as the server had it once its key was set up, every item
/// opened (or not) with the keys and identities fetched for them.
pub struct Loaded {
    kid: Option<String>,
    readers: Vec<i64>,
    holders: Vec<i64>,
    edit: bool,
    items: Vec<(Wire, Opened)>,
}

/// How a save ended.
pub enum Saved {
    /// The server has it: the item as it is now, and what it says.
    Item(Box<(Wire, ItemBody)>),
    /// Sealed with a key no longer in use: the board loads again first.
    Rekey,
}

fn parse<T: serde::de::DeserializeOwned + Default>(v: Option<&Value>) -> T {
    v.cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn ids(v: &Value, key: &str) -> Vec<i64> {
    parse(v.get(key))
}

/// Opens items the server sent, fetching first the identities of whoever
/// saved them that this PC lacks.
async fn open_all(e2e: &E2e, cid: i64, wires: Vec<Wire>) -> Vec<(Wire, Opened)> {
    let mut out: Vec<(Wire, Opened)> = wires
        .into_iter()
        .map(|w| {
            let o = e2e.open_item(&w.e2e, w.at(cid), w.updated_by);
            (w, o)
        })
        .collect();
    let users: HashSet<i64> = out
        .iter()
        .filter_map(|(_, o)| match o {
            Opened::NeedUser(u) => Some(*u),
            _ => None,
        })
        .collect();
    if !users.is_empty() {
        if let Err(e) = e2e
            .fetch(Need {
                users,
                ..Need::default()
            })
            .await
        {
            crate::logln!("tarefas: as identidades de quem mudou o quadro {cid}: {e}");
        }
        for (w, o) in &mut out {
            if matches!(o, Opened::NeedUser(_)) {
                *o = e2e.open_item(&w.e2e, w.at(cid), w.updated_by);
            }
        }
    }
    out
}

/// Opens one item the server sent (an edit that met another), fetching
/// its author's identity if this PC lacks it.
async fn open_one(e2e: &E2e, cid: i64, w: &Wire) -> Option<ItemBody> {
    let mut o = e2e.open_item(&w.e2e, w.at(cid), w.updated_by);
    if let Opened::NeedUser(u) = o {
        e2e.fetch(Need {
            users: [u].into_iter().collect(),
            ..Need::default()
        })
        .await
        .ok()?;
        o = e2e.open_item(&w.e2e, w.at(cid), w.updated_by);
    }
    match o {
        Opened::Open(b) => Some(*b),
        _ => None,
    }
}

/// The board's key, set up for those who read it now: made by the first
/// editor who opens it (with its first column), passed on to the readers
/// without it, and made anew once someone who had it no longer reads the
/// board, everything sealed again with the new one. `items`: with the
/// columns and tasks (and so, may make a new key). The board as the server
/// has it once that is done.
async fn key_setup(
    api: &Api,
    e2e: &E2e,
    cid: i64,
    allowed: Option<&Allowed>,
    items: bool,
) -> Result<Value, String> {
    let path = |lost: bool| {
        let mut q = Vec::new();
        if !items {
            q.push("items=0");
        }
        if lost {
            q.push("lost=1");
        }
        if q.is_empty() {
            format!("/channels/{cid}/tasks")
        } else {
            format!("/channels/{cid}/tasks?{}", q.join("&"))
        }
    };
    let get = |lost: bool| {
        let path = path(lost);
        async move { api.call(&Req::get(path)).await.map_err(|e| e.message) }
    };
    let mut v = get(false).await?;
    // At most a few rounds: each step changes the board, which is read
    // again (someone else may have changed it too).
    for _ in 0..3 {
        let copies: Vec<KeyCopy> = parse(v.get("keys"));
        let kid = v.get("kid").and_then(Value::as_str).map(str::to_owned);
        let taken = e2e
            .take_board_keys(cid, &copies, kid.as_deref(), allowed)
            .await;
        if taken.lost {
            crate::logln!(
                "tarefas: minha cópia da chave do quadro {cid} não abre aqui; pedindo outra"
            );
            v = get(true).await?;
        }
        let edit = v.get("edit").and_then(Value::as_bool) == Some(true);
        let rekey = v.get("rekey").and_then(Value::as_bool) == Some(true);
        let readers = ids(&v, "readers");
        let holders = ids(&v, "holders");
        let trusted: HashSet<i64> = readers
            .iter()
            .copied()
            .filter(|u| match allowed {
                Some(Allowed::Within(m)) | Some(Allowed::Exactly(m)) => m.contains(u),
                None => true,
            })
            .collect();
        match kid {
            None if edit => {
                first_key(api, e2e, cid, allowed).await?;
            }
            Some(kid) if e2e.has_board_key(cid, &kid) => {
                // Someone who had it and no longer reads the board.
                let gone = holders.iter().any(|h| !readers.contains(h));
                if edit && items && (rekey || gone) {
                    rotate(api, e2e, cid, allowed, &kid, &v).await?;
                } else {
                    let missing: HashSet<i64> = trusted
                        .iter()
                        .copied()
                        .filter(|u| !holders.contains(u))
                        .collect();
                    if !missing.is_empty() {
                        share(api, e2e, cid, allowed, &kid, &missing).await;
                    }
                    return Ok(v);
                }
            }
            _ => return Ok(v),
        }
        v = get(false).await?;
    }
    Ok(v)
}

/// The board's first key, with its first column ("A fazer").
async fn first_key(
    api: &Api,
    e2e: &E2e,
    cid: i64,
    allowed: Option<&Allowed>,
) -> Result<(), String> {
    let k = e2e.new_board_key(cid, allowed).await?;
    let kid = k.id();
    let r = api
        .call(
            &Req::post(format!("/channels/{cid}/tasks/keys"))
                .with(json!({ "kid": kid, "prev": "", "keys": k.copies })),
        )
        .await
        .map_err(|e| e.message)?;
    // Someone else's came first: theirs is the one.
    if r.get("stale").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    e2e.adopt_board_key(cid, &k);
    crate::logln!("tarefas: o quadro {cid} ganhou sua primeira chave");
    let iid = sealed::item_id();
    let body = ItemBody {
        ts: now_ms(),
        t: t!("tasks.first_column").to_owned(),
        ..ItemBody::default()
    };
    let env = e2e.seal_item(
        &kid,
        At {
            cid,
            iid: &iid,
            kind: ItemKind::Bucket.wire(),
            rev: 1,
        },
        &body,
    )?;
    if let Err(e) = api
        .call(
            &Req::put(format!("/channels/{cid}/tasks/items/{iid}"))
                .with(json!({ "kind": "bucket", "parent": "", "base": 0, "e2e": env })),
        )
        .await
    {
        crate::logln!("tarefas: a primeira coluna do quadro {cid}: {}", e.message);
    }
    Ok(())
}

/// The key in use passed on to readers who lack it (best effort: those
/// whose keys do not hold here get it from someone else).
async fn share(
    api: &Api,
    e2e: &E2e,
    cid: i64,
    allowed: Option<&Allowed>,
    kid: &str,
    missing: &HashSet<i64>,
) {
    match e2e.share_board_key(cid, kid, missing, allowed).await {
        Ok(copies) if !copies.is_empty() => {
            let n = copies.len();
            match api
                .call(
                    &Req::post(format!("/channels/{cid}/tasks/keys"))
                        .with(json!({ "kid": kid, "keys": copies })),
                )
                .await
            {
                Ok(_) => crate::logln!("tarefas: a chave do quadro {cid} passada a {n} pessoa(s)"),
                Err(e) => crate::logln!("tarefas: passando a chave do quadro {cid}: {}", e.message),
            }
        }
        Ok(_) => {}
        Err(e) => crate::logln!("tarefas: passando a chave do quadro {cid}: {e}"),
    }
}

/// A new key for those who read the board now, in place of `old`, and
/// every item this PC opens sealed again with it (and signed by me).
async fn rotate(
    api: &Api,
    e2e: &E2e,
    cid: i64,
    allowed: Option<&Allowed>,
    old: &str,
    board: &Value,
) -> Result<(), String> {
    let k = e2e.new_board_key(cid, allowed).await?;
    let kid = k.id();
    let r = api
        .call(
            &Req::post(format!("/channels/{cid}/tasks/keys"))
                .with(json!({ "kid": kid, "prev": old, "keys": k.copies })),
        )
        .await
        .map_err(|e| e.message)?;
    if r.get("stale").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    e2e.adopt_board_key(cid, &k);
    let wires: Vec<Wire> = parse(board.get("items"));
    let total = wires.len();
    let mut batch = Vec::new();
    let mut size = 0;
    let mut done = 0;
    for (w, o) in open_all(e2e, cid, wires).await {
        let Opened::Open(mut body) = o else {
            continue;
        };
        body.na.clear();
        let at = At {
            cid,
            iid: &w.id,
            kind: &w.kind,
            rev: w.rev + 1,
        };
        let env = e2e.seal_item(&kid, at, &body)?;
        let n = env.to_string().len();
        if !batch.is_empty() && (batch.len() >= RESEAL_ITEMS || size + n > RESEAL_BYTES) {
            done += reseal(api, cid, &kid, std::mem::take(&mut batch)).await?;
            size = 0;
        }
        size += n;
        batch.push(json!({ "id": w.id, "base": w.rev, "e2e": env }));
    }
    if !batch.is_empty() {
        done += reseal(api, cid, &kid, batch).await?;
    }
    crate::logln!(
        "tarefas: chave nova no quadro {cid}; {done} de {total} item(ns) selados de novo"
    );
    Ok(())
}

async fn reseal(api: &Api, cid: i64, kid: &str, items: Vec<Value>) -> Result<usize, String> {
    let r = api
        .call(
            &Req::put(format!("/channels/{cid}/tasks/reseal"))
                .with(json!({ "kid": kid, "items": items })),
        )
        .await
        .map_err(|e| e.message)?;
    Ok(r.get("items").and_then(Value::as_array).map_or(0, Vec::len))
}

/// The board on its way here: its key set up, then everything opened.
async fn sync(api: &Api, e2e: &E2e, cid: i64, allowed: Option<&Allowed>) -> Result<Loaded, String> {
    let v = key_setup(api, e2e, cid, allowed, true).await?;
    let wires: Vec<Wire> = parse(v.get("items"));
    Ok(Loaded {
        kid: v.get("kid").and_then(Value::as_str).map(str::to_owned),
        readers: ids(&v, "readers"),
        holders: ids(&v, "holders"),
        edit: v.get("edit").and_then(Value::as_bool) == Some(true),
        items: open_all(e2e, cid, wires).await,
    })
}

/// One save of an item: sealed as the version after `rev`, and sent; met
/// by another edit, merged with it and sent again.
struct SaveJob {
    cid: i64,
    iid: String,
    kind: ItemKind,
    parent: String,
    kid: String,
    rev: i64,
    base: Option<ItemBody>,
    mine: ItemBody,
}

impl SaveJob {
    async fn run(&self, api: &Api, e2e: &E2e) -> Result<Saved, String> {
        let mut rev = self.rev;
        let mut base = self.base.clone();
        let mut mine = self.mine.clone();
        for _ in 0..4 {
            // Whom this version assigns it to: they hear of it.
            let before = base.as_ref().map(|b| b.a.clone()).unwrap_or_default();
            mine.na = mine
                .a
                .iter()
                .copied()
                .filter(|u| !before.contains(u))
                .collect();
            mine.ts = now_ms();
            let at = At {
                cid: self.cid,
                iid: &self.iid,
                kind: self.kind.wire(),
                rev: rev + 1,
            };
            let env = e2e.seal_item(&self.kid, at, &mine)?;
            if env.get("c").and_then(Value::as_str).map_or(0, str::len) > sealed::SEALED_MAX {
                return Err(t!("tasks.too_big").into());
            }
            let v = api
                .call(
                    &Req::put(format!("/channels/{}/tasks/items/{}", self.cid, self.iid)).with(
                        json!({ "kind": self.kind.wire(), "parent": self.parent, "base": rev, "e2e": env }),
                    ),
                )
                .await
                .map_err(|e| e.message)?;
            if let Some(item) = v.get("item") {
                let w: Wire = serde_json::from_value(item.clone())
                    .map_err(|_| t!("tasks.save_failed").to_owned())?;
                return Ok(Saved::Item(Box::new((w, mine))));
            }
            if v.get("rekey").and_then(Value::as_bool) == Some(true) {
                return Ok(Saved::Rekey);
            }
            let Some(now) = v.get("conflict") else {
                return Err(t!("tasks.save_failed").into());
            };
            let w: Wire = serde_json::from_value(now.clone())
                .map_err(|_| t!("tasks.save_failed").to_owned())?;
            let theirs = open_one(e2e, self.cid, &w)
                .await
                .ok_or_else(|| t!("tasks.conflict_unreadable").to_owned())?;
            mine = sealed::merge(&base.clone().unwrap_or_default(), &mine, &theirs);
            base = Some(theirs);
            rev = w.rev;
        }
        Err(t!("tasks.too_many_changes").into())
    }
}

/// The date a task is due, if it says one.
pub fn date_of(s: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

impl Core {
    /// Opens board `cid`: what the server has, with its key set up.
    pub fn load_board(&mut self, cid: i64) {
        let b = self.boards.entry(cid).or_insert_with(|| Board::new(cid));
        if b.loading {
            b.again = true;
            return;
        }
        match self.e2e.state() {
            State::Ready => {}
            // The keys are on their way: it loads once they are here
            // (sealing.rs `e2e_state`).
            State::Starting | State::Off => return,
            _ => {
                b.error = Some(crate::e2e::no_keys_text());
                return;
            }
        }
        b.loading = true;
        let (api, e2e) = (self.api.clone(), self.e2e.clone());
        let allowed = self.known_readers(cid);
        self.spawn(async move {
            Msg::Board {
                cid,
                result: sync(&api, &e2e, cid, allowed.as_ref()).await,
            }
        });
    }

    /// The board came (or did not).
    pub(super) fn board_loaded(&mut self, cid: i64, result: Result<Loaded, String>) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        b.loading = false;
        match result {
            Err(e) => {
                crate::logln!("tarefas: o quadro {cid}: {e}");
                b.error = Some(e);
            }
            Ok(l) => {
                b.error = None;
                b.loaded = true;
                b.stale = false;
                b.kid = l.kid;
                b.readers = l.readers;
                b.holders = l.holders;
                b.edit = l.edit;
                let here: HashSet<String> = l.items.iter().map(|(w, _)| w.id.clone()).collect();
                // Gone from the server, unless still on its way there.
                b.items.retain(|id, i| i.rev == 0 || here.contains(id));
                b.local
                    .retain(|id, _| here.contains(id) || b.items.contains_key(id));
                for (w, o) in l.items {
                    b.take(w, o);
                }
            }
        }
        let again = std::mem::take(&mut b.again);
        let retry: Vec<String> = std::mem::take(&mut b.retry).into_iter().collect();
        for iid in retry {
            self.send_item(cid, &iid);
        }
        // What waited on its key, now that it came.
        self.keys_asked.remove(&cid);
        self.retry_waiting(Some(cid));
        if again {
            self.load_board(cid);
        }
    }

    /// A key someone waits for, of a board whose key I have: passed on,
    /// without loading the board.
    fn share_wanted(&mut self, cid: i64) {
        if let Some(b) = self.boards.get(&cid)
            && b.loaded
        {
            self.load_board(cid);
            return;
        }
        // Asked as the app connects, before this PC has its keys: once it
        // does (`share_queued`).
        if self.e2e.state() != State::Ready {
            self.boards_wanted.insert(cid);
            return;
        }
        let (api, e2e) = (self.api.clone(), self.e2e.clone());
        let allowed = self.known_readers(cid);
        self.spawn(async move {
            if let Err(e) = key_setup(&api, &e2e, cid, allowed.as_ref(), false).await {
                crate::logln!("tarefas: passando a chave do quadro {cid}: {e}");
            }
            Msg::BoardKeys(cid)
        });
    }

    /// This PC has its keys now: the boards whose key someone asked for
    /// meanwhile get it passed on.
    pub(super) fn share_queued(&mut self) {
        for cid in std::mem::take(&mut self.boards_wanted) {
            self.share_wanted(cid);
        }
    }

    /// The keys of board `cid` came (`share_wanted`): the items that
    /// waited on them say now whether they assign me something.
    pub(super) fn board_keys(&mut self, cid: i64) {
        self.keys_asked.remove(&cid);
        self.retry_waiting(Some(cid));
    }

    /// A gateway event about a board.
    pub(super) fn tasks_event(&mut self, t: &str, d: Value) {
        let cid = d.get("channelId").and_then(Value::as_i64).unwrap_or(0);
        match t {
            "TASKS_ITEMS" => {
                let wires: Vec<Wire> = parse(d.get("items"));
                self.items_came(cid, wires);
            }
            "TASKS_PLACE" => {
                let moved: Vec<Value> = parse(d.get("moved"));
                self.placed(cid, &moved);
            }
            "TASKS_DELETE" => {
                let gone: Vec<String> = parse(d.get("ids"));
                if let Some(b) = self.boards.get_mut(&cid) {
                    for id in &gone {
                        b.remove(id);
                    }
                }
                self.task_modal_gone(cid);
            }
            // A new key, or a copy for me: the board loads again with it,
            // unless it is one this PC holds already (made here).
            "TASKS_KEYS" => {
                let kid = d.get("kid").and_then(Value::as_str).unwrap_or_default();
                if !kid.is_empty() && self.e2e.has_board_key(cid, kid) {
                    return;
                }
                let open = self.boards.get(&cid).is_some_and(|b| b.loaded);
                if open || self.view.channel() == Some(cid) {
                    self.load_board(cid);
                } else {
                    if let Some(b) = self.boards.get_mut(&cid) {
                        b.stale = true;
                    }
                    // Items that waited on it say now whether they assign
                    // me something.
                    if self.waiting.iter().any(|(c, _)| *c == cid) && self.keys_asked.insert(cid) {
                        self.share_wanted(cid);
                    }
                }
            }
            "TASKS_KEY_WANTED" => self.share_wanted(cid),
            _ => {}
        }
    }

    /// Items of board `cid` that changed: into the board, when it is here,
    /// and whether one assigns me something.
    fn items_came(&mut self, cid: i64, wires: Vec<Wire>) {
        let me = self.me_id();
        let mut need = HashSet::new();
        let mut nokey = false;
        let mut alerts = Vec::new();
        let mut waiting = Vec::new();
        for w in wires {
            let opened = self.e2e.open_item(&w.e2e, w.at(cid), w.updated_by);
            match &opened {
                Opened::Open(body) if body.na.contains(&me) && w.updated_by != me => {
                    alerts.push((w.updated_by, body.t.clone()));
                }
                Opened::NeedUser(u) => {
                    need.insert(*u);
                    waiting.push(w.clone());
                }
                Opened::NoKey => {
                    nokey = true;
                    waiting.push(w.clone());
                }
                _ => {}
            }
            if let Some(b) = self.boards.get_mut(&cid)
                && b.loaded
            {
                b.take(w, opened);
            }
        }
        for w in waiting {
            if self.waiting.len() < WAITING_MAX {
                self.waiting.push((cid, w));
            }
        }
        for (by, title) in alerts {
            self.task_alert(cid, by, &title);
        }
        if !need.is_empty() {
            self.fetch_keys(Need {
                users: need,
                ..Need::default()
            });
        }
        if nokey && self.keys_asked.insert(cid) {
            self.share_wanted(cid);
        }
    }

    /// The items that waited for a key or an identity, tried again (of
    /// board `cid` only, or all of them).
    pub(super) fn retry_waiting(&mut self, cid: Option<i64>) {
        let me = self.me_id();
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|(c, _)| cid.is_none_or(|x| x == *c));
        self.waiting = later;
        let mut alerts = Vec::new();
        for (c, w) in now {
            let opened = self.e2e.open_item(&w.e2e, w.at(c), w.updated_by);
            match &opened {
                Opened::Open(body) => {
                    if body.na.contains(&me) && w.updated_by != me {
                        alerts.push((c, w.updated_by, body.t.clone()));
                    }
                }
                // Still waiting on the key (nobody has passed it to me
                // yet): until its TASKS_KEYS comes.
                Opened::NoKey if self.waiting.len() < WAITING_MAX => {
                    self.waiting.push((c, w.clone()))
                }
                _ => {}
            }
            if let Some(b) = self.boards.get_mut(&c)
                && b.loaded
            {
                b.take(w, opened);
            }
        }
        for (c, by, title) in alerts {
            self.task_alert(c, by, &title);
        }
    }

    /// The items of the open boards that were locked, tried again: the
    /// keys and identities they waited for came.
    pub(super) fn reopen_boards(&mut self) {
        let e2e = self.e2e.clone();
        for b in self.boards.values_mut() {
            let cid = b.cid;
            for it in b.items.values_mut() {
                if it.seal != ItemSeal::Locked {
                    continue;
                }
                let at = At {
                    cid,
                    iid: &it.id,
                    kind: it.kind.wire(),
                    rev: it.rev,
                };
                match e2e.open_item(&it.env, at, it.updated_by) {
                    Opened::Open(body) => {
                        it.body = *body;
                        it.seal = ItemSeal::Open;
                    }
                    Opened::Refused(why) => it.seal = ItemSeal::Refused(why),
                    _ => {}
                }
            }
        }
        self.retry_waiting(None);
    }

    /// Someone assigned me a task: like a mention, it counts and warns.
    fn task_alert(&mut self, cid: i64, by: i64, title: &str) {
        if self.blocks.contains(&by) {
            return;
        }
        let Some((sid, place)) = self
            .servers
            .iter()
            .find_map(|s| s.channel(cid).map(|c| (s.id, c.label().to_owned())))
        else {
            return;
        };
        if self.notify_level(sid) == NotifyLevel::Nothing {
            return;
        }
        if self.view.channel() == Some(cid) && self.focused {
            return;
        }
        let u = self.unread.entry(cid).or_default();
        u.n += 1;
        u.hot += 1;
        self.set_badge(self.total_hot());
        if self.me.as_ref().is_some_and(|u| u.status == Status::Dnd) {
            return;
        }
        self.sounds.play(Cue::Message);
        let who = self.user(by).name().to_owned();
        let view = View::Server {
            server: sid,
            channel: Some(cid),
        };
        self.notify(
            format!("{who} (#{place})"),
            tf!("tasks.assigned_you", task = title),
            view,
        );
    }

    /// Positions the server gave (a move of mine or someone else's).
    fn placed(&mut self, cid: i64, moved: &[Value]) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        for m in moved {
            let (Some(id), Some(pos)) = (
                m.get("id").and_then(Value::as_str),
                m.get("position").and_then(Value::as_f64),
            ) else {
                continue;
            };
            if let Some(it) = b.items.get_mut(id) {
                it.position = pos;
                if let Some(p) = m.get("parent").and_then(Value::as_str) {
                    it.parent = p.to_owned();
                }
            }
        }
    }

    /// The answer to a move or a deletion: what the server did, here too.
    pub(super) fn board_answer(&mut self, cid: i64, v: &Value) {
        if let Some(moved) = v.get("moved").and_then(Value::as_array) {
            let moved = moved.clone();
            self.placed(cid, &moved);
        }
        if let Some(gone) = v.get("ids").and_then(Value::as_array)
            && let Some(b) = self.boards.get_mut(&cid)
        {
            for id in gone.iter().filter_map(Value::as_str) {
                b.remove(id);
            }
        }
    }

    // ------------------------------------------------------------ editing

    /// Item `iid` of board `cid` saved as `body`: shown so at once, and
    /// sent when the save before it (if any) is back.
    pub fn save_item(&mut self, cid: i64, iid: &str, body: ItemBody) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        if !b.items.contains_key(iid) && iid != SETTINGS {
            return;
        }
        if iid == SETTINGS && !b.items.contains_key(iid) {
            // The settings, the first time: an item like any other.
            b.items.insert(
                iid.to_owned(),
                TaskItem {
                    id: iid.to_owned(),
                    kind: ItemKind::Board,
                    parent: String::new(),
                    position: 0.0,
                    rev: 0,
                    env: Value::Null,
                    body: ItemBody::default(),
                    seal: ItemSeal::Open,
                    created: now_ms(),
                    created_by: 0,
                    updated: now_ms(),
                    updated_by: 0,
                },
            );
        }
        self.task_seq += 1;
        let seq = self.task_seq;
        if let Some(b) = self.boards.get_mut(&cid) {
            b.local.insert(iid.to_owned(), (seq, body));
        }
        self.send_item(cid, iid);
    }

    fn send_item(&mut self, cid: i64, iid: &str) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        if b.saving.contains_key(iid) {
            return;
        }
        let (Some((seq, mine)), Some(item), Some(kid)) =
            (b.local.get(iid).cloned(), b.items.get(iid), b.kid.clone())
        else {
            return;
        };
        let job = SaveJob {
            cid,
            iid: iid.to_owned(),
            kind: item.kind,
            parent: item.parent.clone(),
            kid,
            rev: item.rev,
            base: (item.rev > 0 && item.seal == ItemSeal::Open).then(|| item.body.clone()),
            mine,
        };
        b.saving.insert(iid.to_owned(), seq);
        let (api, e2e) = (self.api.clone(), self.e2e.clone());
        self.spawn(async move {
            let result = job.run(&api, &e2e).await;
            Msg::TaskSaved {
                cid,
                iid: job.iid,
                seq,
                result,
            }
        });
    }

    /// A save came back.
    pub(super) fn task_saved(
        &mut self,
        cid: i64,
        iid: String,
        seq: u64,
        result: Result<Saved, String>,
    ) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        b.saving.remove(&iid);
        match result {
            Ok(Saved::Item(saved)) => {
                let (w, body) = *saved;
                b.take(w, Opened::Open(Box::new(body)));
                let moved = b.early_moves.remove(&iid);
                let newer = b.local.get(&iid).is_some_and(|(s, _)| *s != seq);
                if newer {
                    self.send_item(cid, &iid);
                } else {
                    b.local.remove(&iid);
                }
                if let Some((parent, before)) = moved {
                    self.place_item(cid, &iid, &parent, before.as_deref());
                }
            }
            Ok(Saved::Rekey) => {
                b.retry.insert(iid);
                self.load_board(cid);
            }
            Err(e) => {
                b.local.remove(&iid);
                if b.items.get(&iid).is_some_and(|i| i.rev == 0) {
                    b.items.remove(&iid);
                }
                self.toast(e);
            }
        }
    }

    /// A new item of `kind` in `parent` ("" for a column), saying `body`.
    fn new_item(
        &mut self,
        cid: i64,
        kind: ItemKind,
        parent: &str,
        body: ItemBody,
    ) -> Option<String> {
        let me = self.me_id();
        let b = self.boards.get_mut(&cid)?;
        let iid = sealed::item_id();
        let position = b.new_position(kind, parent);
        b.items.insert(
            iid.clone(),
            TaskItem {
                id: iid.clone(),
                kind,
                parent: parent.to_owned(),
                position,
                rev: 0,
                env: Value::Null,
                body: ItemBody::default(),
                seal: ItemSeal::Open,
                created: now_ms(),
                created_by: me,
                updated: now_ms(),
                updated_by: me,
            },
        );
        self.save_item(cid, &iid, body);
        Some(iid)
    }

    /// "Adicionar tarefa" in a column.
    pub fn new_task(&mut self, cid: i64, bucket: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let body = ItemBody {
            ts: now_ms(),
            t: title.chars().take(sealed::TITLE_MAX).collect(),
            ..ItemBody::default()
        };
        self.new_item(cid, ItemKind::Task, bucket, body);
    }

    /// "Adicionar nova coluna".
    pub fn new_bucket(&mut self, cid: i64, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let body = ItemBody {
            ts: now_ms(),
            t: name.chars().take(sealed::TITLE_MAX).collect(),
            ..ItemBody::default()
        };
        self.new_item(cid, ItemKind::Bucket, "", body);
    }

    /// A column renamed.
    pub fn rename_bucket(&mut self, cid: i64, iid: &str, name: &str) {
        let name: String = name.trim().chars().take(sealed::TITLE_MAX).collect();
        let Some(mut body) = self.boards.get(&cid).and_then(|b| b.shown(iid)).cloned() else {
            return;
        };
        if name.is_empty() || name == body.t {
            return;
        }
        body.t = name;
        self.save_item(cid, iid, body);
    }

    /// The task's circle: done, or not done any more.
    pub fn toggle_done(&mut self, cid: i64, iid: &str) {
        let Some(mut body) = self.boards.get(&cid).and_then(|b| b.shown(iid)).cloned() else {
            return;
        };
        body.p = if body.done() { 0 } else { 100 };
        self.save_item(cid, iid, body);
    }

    /// A task to column `parent`, before task `before` (None: the end); a
    /// column (`parent` ""), before column `before`.
    pub fn place_item(&mut self, cid: i64, iid: &str, parent: &str, before: Option<&str>) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        let Some(kind) = b.items.get(iid).map(|i| i.kind) else {
            return;
        };
        // Here at once; the server's numbers follow.
        let siblings: Vec<(String, f64)> = Board::sorted(
            b.items
                .values()
                .filter(|i| i.kind == kind && i.parent == parent && i.id != iid)
                .collect(),
        )
        .into_iter()
        .map(|i| (i.id.clone(), i.position))
        .collect();
        let at = before.and_then(|x| siblings.iter().position(|(s, _)| s == x));
        let position = match at {
            Some(i) => {
                let next = siblings[i].1;
                let prev = if i == 0 {
                    next - 2.0
                } else {
                    siblings[i - 1].1
                };
                (prev + next) / 2.0
            }
            None => siblings.last().map_or(0.0, |(_, p)| p + 1.0),
        };
        if let Some(it) = b.items.get_mut(iid) {
            it.parent = parent.to_owned();
            it.position = position;
        }
        // Not on the server yet: moved there once it is (`task_saved`).
        if b.items.get(iid).is_some_and(|i| i.rev == 0) {
            b.early_moves.insert(
                iid.to_owned(),
                (parent.to_owned(), before.map(str::to_owned)),
            );
            return;
        }
        let before = at.map(|i| siblings[i].0.clone()).unwrap_or_default();
        self.call(
            Req::put(format!("/channels/{cid}/tasks/items/{iid}/place"))
                .with(json!({ "parent": parent, "before": before })),
            super::Then::Board(cid),
            super::ErrTo::Toast,
        );
    }

    /// A task, or a column with its tasks, deleted.
    pub fn delete_item(&mut self, cid: i64, iid: &str) {
        let Some(b) = self.boards.get_mut(&cid) else {
            return;
        };
        let fresh = b.items.get(iid).is_some_and(|i| i.rev == 0);
        b.remove(iid);
        self.task_modal_gone(cid);
        if !fresh {
            self.call(
                Req::delete(format!("/channels/{cid}/tasks/items/{iid}")),
                super::Then::Board(cid),
                super::ErrTo::Toast,
            );
        }
    }

    // ------------------------------------------------------------ a task's window

    /// Opens a task's window.
    pub fn open_task(&mut self, cid: i64, iid: &str) {
        let Some(body) = self.boards.get(&cid).and_then(|b| b.shown(iid)).cloned() else {
            return;
        };
        self.open_modal(Modal::Task(Box::new(TaskDialog {
            cid,
            iid: iid.to_owned(),
            base: body.clone(),
            draft: body,
            edited: None,
            new_check: String::new(),
            calendar: None,
            people: false,
            labels: false,
            naming: false,
            names: Vec::new(),
        })));
    }

    /// Every frame: a task's window takes what changed on the board
    /// meanwhile, and its edits go once the typing stops.
    pub(super) fn tick_task_dialog(&mut self) {
        let Some(Modal::Task(d)) = &mut self.modal else {
            return;
        };
        let (cid, iid) = (d.cid, d.iid.clone());
        let Some(board) = self.boards.get(&cid) else {
            return;
        };
        let Some(now) = board.shown(&iid).cloned() else {
            // Deleted meanwhile.
            if board.loaded && !board.items.contains_key(&iid) {
                self.modal = None;
                self.toast(t!("tasks.deleted"));
            }
            return;
        };
        if !now.same(&d.base) {
            d.draft = sealed::merge(&d.base, &d.draft, &now);
            d.base = now;
        }
        if d.draft.same(&d.base) {
            return;
        }
        if let Some(at) = d.edited {
            let left = SAVE_AFTER.saturating_sub(at.elapsed());
            if !left.is_zero() {
                self.ctx.request_repaint_after(left);
                return;
            }
        }
        d.edited = None;
        let body = d.draft.clone();
        if board.edit {
            self.save_item(cid, &iid, body);
        }
    }

    /// The task's window closes: what it still had goes.
    pub(super) fn flush_task_dialog(&mut self) {
        if let Some(Modal::Task(d)) = &mut self.modal {
            d.edited = None;
            self.tick_task_dialog();
        }
    }

    /// What decides who reads the boards of server `s`: its members and
    /// their roles, what each role may do, and each board's overrides.
    pub(super) fn readers_print(s: &Server) -> Vec<i64> {
        let mut out = Vec::new();
        let mut members: Vec<&User> = s.members.iter().collect();
        members.sort_by_key(|m| m.id);
        for m in members {
            let mut roles = m.roles.clone();
            roles.sort_unstable();
            out.push(m.id);
            out.extend(roles);
            out.push(-1);
        }
        let mut roles: Vec<(i64, i64)> = s.roles.iter().map(|r| (r.id, r.perms)).collect();
        roles.sort_unstable();
        for (id, perms) in roles {
            out.extend([id, perms]);
        }
        out.push(-2);
        for c in s.channels.iter().filter(|c| c.is_tasks()) {
            let mut ovs: Vec<(i64, i64, i64)> = c
                .overrides
                .iter()
                .map(|o| (o.role_id, o.allow, o.deny))
                .collect();
            ovs.sort_unstable();
            out.push(c.id);
            for (r, a, d) in ovs {
                out.extend([r, a, d]);
            }
            out.push(-3);
        }
        out
    }

    /// Who reads the boards of server `sid` may have changed (someone
    /// left, a role or an override changed): they load again, the one on
    /// screen now, so the key goes to those who read it and a new one is
    /// made once someone who had it no longer does.
    pub(super) fn board_readers_changed(&mut self, sid: i64) {
        let Some(s) = self.server(sid) else {
            return;
        };
        let here: HashSet<i64> = s
            .channels
            .iter()
            .filter(|c| c.is_tasks())
            .map(|c| c.id)
            .collect();
        for b in self.boards.values_mut() {
            if here.contains(&b.cid) {
                b.stale = true;
            }
        }
        if let Some(cid) = self.view.channel().filter(|c| here.contains(c))
            && self.boards.get(&cid).is_some_and(|b| b.loaded)
        {
            self.load_board(cid);
        }
    }

    /// The boards of channels that went (deleted, or no longer mine to
    /// see) go too, with what they showed.
    pub(super) fn forget_lost_boards(&mut self) {
        let here: HashSet<i64> = self
            .servers
            .iter()
            .flat_map(|s| s.channels.iter().map(|c| c.id))
            .collect();
        self.boards.retain(|cid, _| here.contains(cid));
        self.waiting.retain(|(cid, _)| here.contains(cid));
    }

    /// The task in the open window was deleted (here or by someone else).
    fn task_modal_gone(&mut self, cid: i64) {
        let gone = match &self.modal {
            Some(Modal::Task(d)) if d.cid == cid => self
                .boards
                .get(&cid)
                .is_some_and(|b| !b.items.contains_key(&d.iid)),
            _ => false,
        };
        if gone {
            self.modal = None;
        }
    }

    /// The board's labels renamed (its settings).
    pub fn name_labels(&mut self, cid: i64, names: Vec<String>) {
        let mut body = self
            .boards
            .get(&cid)
            .and_then(|b| b.shown(SETTINGS))
            .cloned()
            .unwrap_or_default();
        let mut names: Vec<String> = names
            .into_iter()
            .take(sealed::LABELS)
            .map(|n| n.trim().chars().take(sealed::LABEL_NAME_MAX).collect())
            .collect();
        while names.last().is_some_and(String::is_empty) {
            names.pop();
        }
        if body.ln == names {
            return;
        }
        body.ln = names;
        body.ts = now_ms();
        self.save_item(cid, SETTINGS, body);
    }
}

/// Which of a task's dates the calendar is open for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateField {
    Start,
    Due,
}

/// A task's window: what it showed when it last took the task from the
/// board (`base`), and what it shows and edits (`draft`).
pub struct TaskDialog {
    pub cid: i64,
    pub iid: String,
    pub base: ItemBody,
    pub draft: ItemBody,
    /// When text was last typed: it goes once the typing stops (None: at
    /// the next frame, for a click).
    pub edited: Option<Instant>,
    /// The checklist item being written.
    pub new_check: String,
    /// The calendar open: for which date, and the month shown.
    pub calendar: Option<(DateField, chrono::NaiveDate)>,
    /// The people to assign, on show.
    pub people: bool,
    /// The labels to pick, on show; and their names being edited, with
    /// the names typed.
    pub labels: bool,
    pub naming: bool,
    pub names: Vec<String>,
}
