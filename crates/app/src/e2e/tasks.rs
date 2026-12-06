//! Boards of tasks (a server's "Tarefas" channels, as Microsoft Planner
//! has them in Teams): every column, task and the board's settings is an
//! envelope only its readers open.
//!
//! Each board has a key of its own: 32 random bytes made by the first
//! editor's app, signed and sealed (seal.rs) by whoever shares it for each
//! reader, so the server can neither read it nor hand out one it made. A
//! reader who joins later gets it from the app of anyone who has it, as
//! soon as one is open; someone who leaves keeps the old one, so the next
//! editor's app makes a new key for those who read it now and seals
//! everything again with it (core/tasks.rs).
//!
//! An item is encrypted under a key derived from the board's and its own
//! random id, bound to the board, the key, the item's id, what it is and
//! its version, and signed inside by whoever saved it: the server cannot
//! read it, change it, move it to another item or board, take an old
//! version for a newer one, or put it under someone else's name. What it
//! keeps in the open is where each item goes (the column, the order).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::keys::{Bundle, Trust};
use super::{Allowed, E2e, Inner, Need, no_keys_text, now_ms, prim, seal};
use crate::net::Req;

const DS_BOARD_KEY: &[u8] = b"babutela/e2e/v1/chave-quadro";
const DS_ITEM: &[u8] = b"babutela/e2e/v1/tarefa";
const DS_ITEM_KEY: &[u8] = b"babutela/e2e/v1/chave-tarefa";

/// Board keys kept per board, the newest: an item sealed with an older
/// one has long been sealed again.
const KEYS_KEPT: usize = 16;

/// What one task may hold (a title as long as Planner's, notes, a
/// checklist), and the labels a board has, as Planner's 25.
pub const TITLE_MAX: usize = 255;
pub const NOTES_MAX: usize = 8000;
pub const CHECKS_MAX: usize = 50;
pub const PEOPLE_MAX: usize = 20;
pub const LABELS: usize = 25;
pub const LABEL_NAME_MAX: usize = 40;

/// The most an envelope may be in base64, as the server takes it
/// (worker/src/tasks.rs `MAX_SEALED`).
pub const SEALED_MAX: usize = 131_072;

/// A board key this PC holds.
#[derive(Clone, Serialize, Deserialize)]
pub struct BoardKey {
    #[serde(with = "super::msg::b64_16")]
    pub kid: [u8; 16],
    #[serde(with = "super::keys::b64_32")]
    pub key: [u8; 32],
    pub at: i64,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// What a column, a task or the board's settings says, encrypted and
/// signed. A column has only its name (`t`); the settings, the names of
/// the labels (`ln`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ItemBody {
    /// When it was saved (ms), signed.
    pub ts: i64,
    /// A task's title, a column's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub t: String,
    /// The task's notes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub n: String,
    /// Progress: 0 not started, 50 in progress, 100 done.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub p: u8,
    /// Priority: 1 urgent, 3 important, 5 (or 0) medium, 9 low.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pr: u8,
    /// The start and the due date, "YYYY-MM-DD".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub s: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub d: String,
    /// Who it is assigned to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub a: Vec<i64>,
    /// Who this version assigned it to: they hear of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub na: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub c: Vec<Check>,
    /// Its labels, 0 to 24.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub l: Vec<u8>,
    /// The board's settings: each label's name ("" for none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ln: Vec<String>,
}

/// An item of a task's checklist.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Check {
    /// Its id in the task: random, so two people's items never mix.
    pub i: String,
    #[serde(default)]
    pub t: String,
    /// Checked.
    #[serde(default, skip_serializing_if = "is_false")]
    pub k: bool,
}

impl ItemBody {
    /// Whether two versions say the same, apart from when they were saved
    /// and whom the save assigned.
    pub fn same(&self, other: &ItemBody) -> bool {
        let strip = |b: &ItemBody| ItemBody {
            ts: 0,
            na: Vec::new(),
            ..b.clone()
        };
        strip(self) == strip(other)
    }

    pub fn done(&self) -> bool {
        self.p >= 100
    }
}

/// A fresh id for a checklist item.
pub fn check_id() -> String {
    prim::b64(&prim::random::<6>())
}

/// A fresh id for a column or a task (16 random bytes, as the server
/// takes them).
pub fn item_id() -> String {
    prim::b64(&prim::random::<16>())
}

/// What two edits of `base` make together: each field as whoever changed
/// it left it (mine when both did); the people, the labels and the
/// checklist item by item, with what either added and without what either
/// took away.
pub fn merge(base: &ItemBody, mine: &ItemBody, theirs: &ItemBody) -> ItemBody {
    fn pick<T: PartialEq + Clone>(b: &T, m: &T, t: &T) -> T {
        if m != b { m.clone() } else { t.clone() }
    }
    fn set<T: PartialEq + Clone>(b: &[T], m: &[T], t: &[T]) -> Vec<T> {
        let mut out: Vec<T> = t
            .iter()
            .filter(|x| !(b.contains(x) && !m.contains(x)))
            .cloned()
            .collect();
        for x in m {
            if !b.contains(x) && !out.contains(x) {
                out.push(x.clone());
            }
        }
        out
    }
    let mut checks = Vec::new();
    for tc in &theirs.c {
        let bc = base.c.iter().find(|x| x.i == tc.i);
        let mc = mine.c.iter().find(|x| x.i == tc.i);
        match (bc, mc) {
            // Taken away here.
            (Some(_), None) => {}
            (Some(b), Some(m)) => checks.push(Check {
                i: tc.i.clone(),
                t: pick(&b.t, &m.t, &tc.t),
                k: pick(&b.k, &m.k, &tc.k),
            }),
            (None, Some(m)) => checks.push(m.clone()),
            (None, None) => checks.push(tc.clone()),
        }
    }
    for mc in &mine.c {
        if !base.c.iter().any(|x| x.i == mc.i) && !checks.iter().any(|x| x.i == mc.i) {
            checks.push(mc.clone());
        }
    }
    let longest = base.ln.len().max(mine.ln.len()).max(theirs.ln.len());
    let empty = String::new();
    let at = |v: &[String], i: usize| v.get(i).unwrap_or(&empty).clone();
    let mut names: Vec<String> = (0..longest)
        .map(|i| pick(&at(&base.ln, i), &at(&mine.ln, i), &at(&theirs.ln, i)))
        .collect();
    while names.last().is_some_and(String::is_empty) {
        names.pop();
    }
    ItemBody {
        ts: theirs.ts,
        t: pick(&base.t, &mine.t, &theirs.t),
        n: pick(&base.n, &mine.n, &theirs.n),
        p: pick(&base.p, &mine.p, &theirs.p),
        pr: pick(&base.pr, &mine.pr, &theirs.pr),
        s: pick(&base.s, &mine.s, &theirs.s),
        d: pick(&base.d, &mine.d, &theirs.d),
        a: set(&base.a, &mine.a, &theirs.a),
        na: theirs.na.clone(),
        c: checks,
        l: set(&base.l, &mine.l, &theirs.l),
        ln: names,
    }
}

/// Which version of which item an envelope is: what it is bound to.
#[derive(Clone, Copy)]
pub struct At<'a> {
    pub cid: i64,
    pub iid: &'a str,
    /// "bucket", "task" or "board".
    pub kind: &'a str,
    pub rev: i64,
}

/// The context a board's key is sealed in for each reader: the board and
/// the key's id.
fn key_context(cid: i64, kid: &[u8; 16]) -> Vec<u8> {
    [DS_BOARD_KEY, &cid.to_be_bytes(), kid].concat()
}

fn item_key(key: &[u8; 32], cid: i64, kid: &[u8; 16], n: &[u8; 16]) -> [u8; 32] {
    prim::key32(n, key, &[DS_ITEM_KEY, &cid.to_be_bytes(), kid])
}

fn header(at: At<'_>, kid: &[u8; 16], n: &[u8; 16]) -> Vec<u8> {
    let mut h = Vec::with_capacity(DS_ITEM.len() + 64 + at.iid.len() + at.kind.len());
    h.extend_from_slice(DS_ITEM);
    h.extend_from_slice(&at.cid.to_be_bytes());
    h.extend_from_slice(kid);
    h.extend_from_slice(&(at.iid.len() as u32).to_be_bytes());
    h.extend_from_slice(at.iid.as_bytes());
    h.extend_from_slice(&(at.kind.len() as u32).to_be_bytes());
    h.extend_from_slice(at.kind.as_bytes());
    h.extend_from_slice(&at.rev.to_be_bytes());
    h.extend_from_slice(n);
    h
}

fn to_sign(header: &[u8], uid: i64, body: &[u8]) -> Vec<u8> {
    [header, &uid.to_be_bytes(), body].concat()
}

/// The length a body is padded to: at least 512 bytes, so the short
/// tasks, most of a board, all look alike to the server.
fn padded(len: usize) -> usize {
    (super::msg::padme(len as u64) as usize).max(512)
}

/// `body` as the envelope of version `at`, sealed with the board's key
/// `key` (whose id is `kid`) and signed by me.
fn seal_envelope(
    me: &super::keys::Account,
    key: &[u8; 32],
    kid: &[u8; 16],
    at: At<'_>,
    body: &ItemBody,
) -> Value {
    let n: [u8; 16] = prim::random();
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let h = header(at, kid, &n);
    let sig = me.identity.sign(&to_sign(&h, me.uid, &bytes));
    let mut plain = Vec::with_capacity(padded(68 + bytes.len()));
    plain.extend_from_slice(&sig);
    plain.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    plain.extend_from_slice(&bytes);
    plain.resize(padded(plain.len()), 0);
    prim::seal(&item_key(key, at.cid, kid, &n), [0; 12], &h, &mut plain);
    json!({ "v": 1, "k": prim::b64(kid), "n": prim::b64(&n), "c": prim::b64(&plain) })
}

/// The key id an envelope says it is sealed with.
pub fn envelope_kid(env: &Value) -> Option<[u8; 16]> {
    if env.get("v")?.as_i64()? != 1 {
        return None;
    }
    prim::unb64_n(env.get("k")?.as_str()?)
}

/// The body of an envelope found as version `at`, saved by `author`
/// (whose identity this PC pinned as `identity`).
fn open_envelope(
    env: &Value,
    key: &[u8; 32],
    at: At<'_>,
    author: i64,
    identity: &[u8; 32],
) -> Result<ItemBody, &'static str> {
    let kid = envelope_kid(env).ok_or("envelope inválido")?;
    let n: [u8; 16] = env
        .get("n")
        .and_then(Value::as_str)
        .and_then(prim::unb64_n)
        .ok_or("envelope inválido")?;
    let ct = env
        .get("c")
        .and_then(Value::as_str)
        .and_then(prim::unb64)
        .ok_or("envelope inválido")?;
    let h = header(at, &kid, &n);
    let plain = prim::open(&item_key(key, at.cid, &kid, &n), [0; 12], &h, &ct)
        .ok_or("alterada no caminho, ou de outro lugar")?;
    if plain.len() < 68 {
        return Err("envelope inválido");
    }
    let len = u32::from_be_bytes(plain[64..68].try_into().unwrap_or_default()) as usize;
    let bytes = plain.get(68..68 + len).ok_or("envelope inválido")?;
    if !prim::verify(identity, &to_sign(&h, author, bytes), &plain[..64]) {
        return Err("assinatura não é de quem a salvou");
    }
    serde_json::from_slice(bytes).map_err(|_| "envelope inválido")
}

/// A copy of a board's key sealed for me, as the server hands it out.
#[derive(Clone, Debug, Deserialize)]
pub struct KeyCopy {
    #[serde(default)]
    pub kid: String,
    #[serde(default)]
    pub from: i64,
    #[serde(default)]
    pub key: String,
}

/// An item's id (base64) as its 16 bytes, and back.
pub fn id_bytes(iid: &str) -> Option<[u8; 16]> {
    prim::unb64_n(iid)
}

pub fn id_text(iid: &[u8; 16]) -> String {
    prim::b64(iid)
}

/// What came of the copies sealed for me.
#[derive(Default, Debug)]
pub struct Taken {
    /// Keys this PC did not have, opened now.
    pub opened: usize,
    /// The copy of the key in use is sealed for a key my account no
    /// longer has (a new identity): the server should drop it, for
    /// someone to seal another.
    pub lost: bool,
}

/// A new key for a board, and its copies for the readers (by account).
pub struct NewKey {
    pub kid: [u8; 16],
    pub key: [u8; 32],
    pub copies: Map<String, Value>,
}

impl NewKey {
    /// Its id as the server knows it (base64).
    pub fn id(&self) -> String {
        prim::b64(&self.kid)
    }
}

/// How an item came out.
#[derive(Debug)]
pub enum Opened {
    Open(Box<ItemBody>),
    /// Sealed with a key this PC does not have (yet).
    NoKey,
    /// Saved by someone whose identity this PC does not know yet.
    NeedUser(i64),
    Refused(&'static str),
}

impl E2e {
    fn board_key_of(inner: &Inner, cid: i64, kid: &[u8; 16]) -> Option<[u8; 32]> {
        inner
            .saved
            .as_ref()?
            .boards
            .get(&cid.to_string())?
            .iter()
            .find(|k| &k.kid == kid)
            .map(|k| k.key)
    }

    fn keep_board_key(inner: &mut Inner, cid: i64, kid: [u8; 16], key: [u8; 32]) {
        let Some(saved) = inner.saved.as_mut() else {
            return;
        };
        let list = saved.boards.entry(cid.to_string()).or_default();
        if list.iter().any(|k| k.kid == kid) {
            return;
        }
        list.push(BoardKey {
            kid,
            key,
            at: now_ms(),
        });
        list.sort_by_key(|k| k.at);
        while list.len() > KEYS_KEPT {
            list.remove(0);
        }
        inner.dirty = true;
    }

    /// Whether this PC holds key `kid` (base64) of board `cid`.
    pub fn has_board_key(&self, cid: i64, kid: &str) -> bool {
        prim::unb64_n(kid).is_some_and(|kid| Self::board_key_of(&self.lock(), cid, &kid).is_some())
    }

    /// A key made here, now that the server took it in place of the old.
    pub fn adopt_board_key(&self, cid: i64, k: &NewKey) {
        let mut inner = self.lock();
        Self::keep_board_key(&mut inner, cid, k.kid, k.key);
        self.persist(&mut inner);
    }

    /// Opens the copies of board keys sealed for me (the board's `keys`)
    /// that this PC does not hold yet: each only from someone who may read
    /// the board (`allowed`), and only with their signature. `current` is
    /// the id of the key in use.
    pub async fn take_board_keys(
        &self,
        cid: i64,
        copies: &[KeyCopy],
        current: Option<&str>,
        allowed: Option<&Allowed>,
    ) -> Taken {
        let todo: Vec<&KeyCopy> = copies
            .iter()
            .filter(|c| !self.has_board_key(cid, &c.kid))
            .collect();
        let unknown: HashSet<i64> = {
            let inner = self.lock();
            todo.iter()
                .map(|c| c.from)
                .filter(|u| Self::identities(&inner, *u).is_empty())
                .collect()
        };
        if !unknown.is_empty()
            && let Err(e) = self
                .fetch(Need {
                    users: unknown,
                    ..Need::default()
                })
                .await
        {
            crate::logln!("e2e: as identidades de quem passou a chave do quadro: {e}");
        }
        let mut taken = Taken::default();
        let mut inner = self.lock();
        let Some(me) = inner.account.take() else {
            return taken;
        };
        for c in todo {
            let (Some(kid), Some(sealed)) = (prim::unb64_n::<16>(&c.kid), prim::unb64(&c.key))
            else {
                continue;
            };
            if let Some(Allowed::Within(members)) = allowed
                && !members.contains(&c.from)
            {
                crate::logln!(
                    "e2e: a chave do quadro {cid} veio de {}, que não é membro: recusada",
                    c.from
                );
                continue;
            }
            if seal::key_id(&sealed).is_none_or(|id| me.kem_key(&id).is_none()) {
                if current == Some(c.kid.as_str()) {
                    taken.lost = true;
                }
                continue;
            }
            let context = key_context(cid, &kid);
            let key = Self::identities(&inner, c.from)
                .iter()
                .find_map(|id| seal::open_signed(&me, c.from, id, &context, &sealed))
                .and_then(|k| <[u8; 32]>::try_from(k).ok());
            match key {
                Some(key) => {
                    Self::keep_board_key(&mut inner, cid, kid, key);
                    taken.opened += 1;
                }
                None => crate::logln!(
                    "e2e: a cópia da chave do quadro {cid} passada por {} não abre",
                    c.from
                ),
            }
        }
        inner.account = Some(me);
        if inner.dirty {
            self.persist(&mut inner);
        }
        taken
    }

    /// The readers of board `cid` its key may be sealed for: their keys as
    /// the server hands them out, each its account's newest in the public
    /// record, with the identity pinned here, within `allowed`; mine, the
    /// one this PC has. The others are left out (named in the log).
    async fn board_bundles(
        &self,
        cid: i64,
        allowed: Option<&Allowed>,
    ) -> Result<Vec<Bundle>, String> {
        let v = self
            .api
            .call(&Req::get(format!("/channels/{cid}/e2e/readers")))
            .await
            .map_err(|e| e.message)?;
        let me = self.me().ok_or_else(no_keys_text)?;
        let mut bundles = Vec::new();
        for r in v
            .get("readers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(uid) = r.get("id").and_then(Value::as_i64) else {
                continue;
            };
            if let Some(b) = r.get("keys").and_then(|k| Bundle::parse(uid, k)) {
                bundles.push(b);
            }
        }
        if !bundles.iter().any(|b| b.uid == me) {
            return Err(crate::t!("e2e.not_reader").into());
        }
        self.ensure_listed(&bundles.iter().filter(|b| b.uid != me).collect::<Vec<_>>())
            .await;
        let mut inner = self.lock();
        let mut out = Vec::new();
        for b in bundles {
            if b.uid == me {
                let ok = inner.account.as_ref().is_some_and(|a| {
                    a.identity.public() == b.identity && a.current().public == b.kem
                });
                if !ok {
                    return Err(
                        "O servidor entregou outra chave em meu nome: nada foi enviado.".into(),
                    );
                }
                out.push(b);
                continue;
            }
            if let Some(Allowed::Within(members)) = allowed
                && !members.contains(&b.uid)
            {
                crate::logln!(
                    "e2e: {} lê o quadro {cid} sem estar na lista de membros: fica sem a chave",
                    b.uid
                );
                continue;
            }
            if !Self::listed(&inner, &b) {
                crate::logln!("e2e: a chave de {} está fora do registro público", b.uid);
                inner.alert = Some(super::Alert::Unlisted(b.uid));
                continue;
            }
            match self.take_bundle(&mut inner, b.clone()) {
                Trust::New | Trust::Same => out.push(b),
                Trust::Changed => crate::logln!(
                    "e2e: a chave de segurança de {} mudou: fica sem a chave do quadro até ser aceita",
                    b.uid
                ),
                Trust::Unlisted => {}
            }
        }
        if inner.dirty {
            self.persist(&mut inner);
        }
        Ok(out)
    }

    fn seal_copies(
        &self,
        cid: i64,
        kid: &[u8; 16],
        key: &[u8; 32],
        bundles: &[Bundle],
    ) -> Result<Map<String, Value>, String> {
        let inner = self.lock();
        let me = inner.account.as_ref().ok_or_else(no_keys_text)?;
        let context = key_context(cid, kid);
        let mut out = Map::new();
        for b in bundles {
            let sealed = seal::seal_signed(me, b, &context, key)
                .ok_or("não deu para selar a chave do quadro")?;
            out.insert(b.uid.to_string(), json!(prim::b64(&sealed)));
        }
        Ok(out)
    }

    /// A new key for board `cid`, sealed for each of its readers (me
    /// included), to go to the server; kept here once it took it
    /// (`adopt_board_key`).
    pub async fn new_board_key(
        &self,
        cid: i64,
        allowed: Option<&Allowed>,
    ) -> Result<NewKey, String> {
        let bundles = self.board_bundles(cid, allowed).await?;
        let kid: [u8; 16] = prim::random();
        let key: [u8; 32] = prim::random();
        let copies = self.seal_copies(cid, &kid, &key, &bundles)?;
        Ok(NewKey { kid, key, copies })
    }

    /// The key in use of board `cid` (`kid`), sealed for those of `to`
    /// whose keys hold, for the server to hand them.
    pub async fn share_board_key(
        &self,
        cid: i64,
        kid: &str,
        to: &HashSet<i64>,
        allowed: Option<&Allowed>,
    ) -> Result<Map<String, Value>, String> {
        let kid16: [u8; 16] = prim::unb64_n(kid).ok_or("chave do quadro inválida")?;
        let key = Self::board_key_of(&self.lock(), cid, &kid16)
            .ok_or("este PC não tem a chave do quadro")?;
        let bundles: Vec<Bundle> = self
            .board_bundles(cid, allowed)
            .await?
            .into_iter()
            .filter(|b| to.contains(&b.uid))
            .collect();
        self.seal_copies(cid, &kid16, &key, &bundles)
    }

    /// `body` as version `at` of an item of the board, sealed with its key
    /// `kid` (base64) and signed by me.
    pub fn seal_item(&self, kid: &str, at: At<'_>, body: &ItemBody) -> Result<Value, String> {
        let kid16: [u8; 16] = prim::unb64_n(kid).ok_or("chave do quadro inválida")?;
        let inner = self.lock();
        let key = Self::board_key_of(&inner, at.cid, &kid16)
            .ok_or_else(|| crate::t!("tasks.no_key").to_owned())?;
        let me = inner.account.as_ref().ok_or_else(no_keys_text)?;
        Ok(seal_envelope(me, &key, &kid16, at, body))
    }

    /// The envelope of version `at` of an item, saved by `author`.
    pub fn open_item(&self, env: &Value, at: At<'_>, author: i64) -> Opened {
        let Some(kid) = envelope_kid(env) else {
            return Opened::Refused("envelope inválido");
        };
        let inner = self.lock();
        let Some(key) = Self::board_key_of(&inner, at.cid, &kid) else {
            return Opened::NoKey;
        };
        let ids = Self::identities(&inner, author);
        if ids.is_empty() {
            return Opened::NeedUser(author);
        }
        let mut last = "assinatura não é de quem a salvou";
        for id in &ids {
            match open_envelope(env, &key, at, author, id) {
                Ok(body) => return Opened::Open(Box::new(body)),
                Err(e) => last = e,
            }
        }
        Opened::Refused(last)
    }
}
