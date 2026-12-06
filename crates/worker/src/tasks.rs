//! A channel of tasks ("Tarefas"), as Microsoft Planner has them in a
//! Teams channel: columns of task cards, each task with its details.
//!
//! Everything a person writes or picks there (a column's name, a task's
//! title, notes, checklist, people, dates, priority, progress, the names of
//! the labels) is encrypted and signed on their PC with the board's key
//! (crates/app/src/e2e/tasks.rs). The server keeps the envelopes as they
//! come and knows only how many columns and tasks there are, their order,
//! and who changed what and when.
//!
//! The board's key: 32 random bytes made by the first editor's app, signed
//! and sealed by whoever shares it for each person who reads the channel
//! (`task_keys`, one copy each). A person without a copy asks
//! (`task_wants`); the apps of those who have it answer, now or when they
//! next connect. Someone who had a copy and no longer reads the channel is
//! still listed among the holders, so the next editor's app makes a new key
//! for those who read it now and seals everything again with it.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::db::{Db, Row, RowExt, ids};
use crate::e2e::{is_b64, is_b64_text, reader_ids};
use crate::model::{Access, P_SEND};
use crate::params;
use crate::routes::Req;
use crate::state::State;
use crate::util::*;

/// What a column, a task or the board's settings may hold encrypted, in
/// base64: the app's limits (a title of 255 characters, notes of 8000, a
/// checklist of 50 items) padded, with room to spare.
const MAX_SEALED: usize = 131_072;
/// Everything a board holds encrypted: it all goes to whoever opens it, in
/// one answer.
const MAX_BOARD_BYTES: i64 = 8 << 20;
/// A copy of the board's key sealed for one person (signed): 8 + 1120 +
/// 64 + 32 + 16 bytes, in base64.
const MAX_KEY_COPY: usize = 2048;
/// The most a board holds.
const MAX_TASKS: i64 = 5000;
const MAX_BUCKETS: i64 = 200;
/// Items sealed again in one request, after the key changed.
const MAX_RESEAL: usize = 200;
/// The most one TASKS_ITEMS event carries of envelopes (a bigger batch
/// goes in several).
const EVENT_BYTES: usize = 256 * 1024;
/// The board's settings (the names of its labels): the one item with a
/// fixed id.
const BOARD_ITEM: &str = "board";

const HOUR: i64 = 3_600_000;
const MINUTE: i64 = 60_000;

const NOT_TASKS: &str = "Esse canal não é de tarefas.";
const MAY_NOT_EDIT: &str = "Você não pode mudar as tarefas deste canal.";
const TOO_FAST: &str = "Você está mudando as tarefas rápido demais. Espere um pouco.";
const GONE: &str = "Essa tarefa não existe mais.";
const NO_COLUMN: &str = "Essa coluna não existe mais.";
const INVALID: &str = "Tarefa inválida.";
const FULL: &str = "Esse quadro está cheio: apague tarefas antigas antes de criar outras.";

/// The channel, if it is one of tasks that `uid` reads.
fn board_access(st: &State, q: &Req) -> ApiResult<Access> {
    let a = st.access(q.uid, q.param("cid")?)?;
    if a.c.str("type") != "tasks" {
        return fail(400, NOT_TASKS);
    }
    Ok(a)
}

fn may_edit(a: &Access) -> ApiResult<()> {
    if a.perms & P_SEND == 0 {
        return fail(403, MAY_NOT_EDIT);
    }
    Ok(())
}

/// The board's row: the key in use (`kid`), how much it holds (`bytes`),
/// and whether it needs a new key (`rekey`). None before its first key.
fn board_row(st: &State, cid: i64) -> ApiResult<Option<Row>> {
    st.db.get(
        "SELECT kid, bytes, rekey FROM task_boards WHERE channel_id = ?",
        params![cid],
    )
}

fn current_kid(st: &State, cid: i64) -> ApiResult<Option<String>> {
    Ok(board_row(st, cid)?.map(|r| r.str("kid").to_owned()))
}

fn holders(st: &State, cid: i64, kid: &str) -> ApiResult<Vec<i64>> {
    Ok(ids(
        &st.db.all(
            "SELECT user_id FROM task_keys WHERE channel_id = ? AND kid = ? ORDER BY user_id",
            params![cid, kid],
        )?,
        "user_id",
    ))
}

/// Whether `v` has the shape of an envelope sealed with key `kid`: its
/// version, the key's id, its own random id and the encrypted bytes.
fn valid_envelope(v: &Value, kid: &str) -> bool {
    let Some(o) = v.as_object() else {
        return false;
    };
    o.len() == 4
        && o.get("v").and_then(Value::as_i64) == Some(1)
        && str(o.get("k")) == kid
        && is_b64(&str(o.get("n")), 16)
        && is_b64_text(&str(o.get("c")), MAX_SEALED)
}

/// A column, a task or the board's settings, as the apps get them.
fn item_json(r: &Row) -> Value {
    json!({
        "id": r.val("id"),
        "kind": r.val("kind"),
        "parent": r.val("parent"),
        "position": r.val("position"),
        "rev": r.val("rev"),
        "e2e": serde_json::from_str::<Value>(r.str("sealed")).unwrap_or(Value::Null),
        "created": r.val("created"),
        "created_by": r.val("created_by"),
        "updated": r.val("updated"),
        "updated_by": r.val("updated_by"),
    })
}

fn item_row(st: &State, cid: i64, id: &str) -> ApiResult<Option<Row>> {
    st.db.get(
        "SELECT * FROM task_items WHERE channel_id = ? AND id = ?",
        params![cid, id],
    )
}

fn position_of(r: &Row) -> f64 {
    r.get("position").and_then(Value::as_f64).unwrap_or(0.0)
}

/// Keeps the count of what the board holds encrypted.
fn add_bytes(st: &State, cid: i64, delta: i64) -> ApiResult<()> {
    if delta != 0 {
        st.db.run(
            "UPDATE task_boards SET bytes = MAX(bytes + ?, 0) WHERE channel_id = ?",
            params![delta, cid],
        )?;
    }
    Ok(())
}

/// Sends items to everyone who sees the board, a few at a time.
fn emit_items(st: &State, c: &Row, items: Vec<Value>) -> ApiResult<()> {
    let cid = c.int("id");
    let mut batch = Vec::new();
    let mut size = 0;
    for it in items {
        let n = it.to_string().len();
        if !batch.is_empty() && size + n > EVENT_BYTES {
            let d = json!({ "channelId": cid, "items": std::mem::take(&mut batch) });
            st.emit_channel(c, "TASKS_ITEMS", &d, 0)?;
            size = 0;
        }
        size += n;
        batch.push(it);
    }
    if !batch.is_empty() {
        st.emit_channel(
            c,
            "TASKS_ITEMS",
            &json!({ "channelId": cid, "items": batch }),
            0,
        )?;
    }
    Ok(())
}

/// GET /api/channels/{cid}/tasks: the board as this person can have it:
/// the key in use and the copies of keys sealed for them, every item (none
/// with `items=0`), who reads the channel, who has the key, and whether it
/// needs a new one. Someone without the key asks for it: the apps of those
/// who have it and are online hear of it now, the others when they
/// connect. With `lost=1`, the copy I have of the key in use does not open
/// on my PC (sealed for keys my account no longer has): it goes, and I ask
/// again.
pub fn board(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    let cid = a.c.int("id");
    let row = board_row(st, cid)?;
    let kid = row.as_ref().map(|r| r.str("kid").to_owned());
    if q.query("lost") == "1"
        && let Some(k) = &kid
    {
        st.db.run(
            "DELETE FROM task_keys WHERE channel_id = ? AND kid = ? AND user_id = ?",
            params![cid, k, q.uid],
        )?;
    }
    let keys: Vec<Value> = st
        .db
        .all(
            "SELECT kid, sender_id, sealed FROM task_keys WHERE channel_id = ? AND user_id = ?",
            params![cid, q.uid],
        )?
        .iter()
        .map(|r| json!({ "kid": r.val("kid"), "from": r.val("sender_id"), "key": r.val("sealed") }))
        .collect();
    let items: Vec<Value> = if q.query("items") == "0" {
        Vec::new()
    } else {
        st.db
            .all(
                "SELECT * FROM task_items WHERE channel_id = ? ORDER BY position, id",
                params![cid],
            )?
            .iter()
            .map(item_json)
            .collect()
    };
    let readers = reader_ids(st, &a.c)?;
    let holders = match &kid {
        Some(k) => holders(st, cid, k)?,
        None => Vec::new(),
    };
    if kid.is_some() {
        if holders.contains(&q.uid) {
            // Those who asked and no longer read it need nothing.
            let reading: HashSet<i64> = readers.iter().copied().collect();
            for w in ids(
                &st.db.all(
                    "SELECT user_id FROM task_wants WHERE channel_id = ?",
                    params![cid],
                )?,
                "user_id",
            ) {
                if !reading.contains(&w) {
                    st.db.run(
                        "DELETE FROM task_wants WHERE channel_id = ? AND user_id = ?",
                        params![cid, w],
                    )?;
                }
            }
        } else if readers.contains(&q.uid) {
            st.db.run(
                "INSERT OR IGNORE INTO task_wants(channel_id, user_id, created) VALUES(?, ?, ?)",
                params![cid, q.uid, now()],
            )?;
            // Once a minute is enough: the board opened again asks nothing new.
            if st.hit(&format!("task-want:{cid}:{}", q.uid), 1, MINUTE) {
                let d = json!({ "channelId": cid });
                for uid in st.audience(&a.c)? {
                    if uid != q.uid && holders.contains(&uid) {
                        st.send(uid, "TASKS_KEY_WANTED", &d);
                    }
                }
            }
        }
    }
    Ok(json!({
        "kid": kid,
        "keys": keys,
        "items": items,
        "readers": readers,
        "holders": holders,
        "edit": a.perms & P_SEND != 0,
        "rekey": row.is_some_and(|r| r.int("rekey") != 0),
    }))
}

/// POST /api/channels/{cid}/tasks/keys {kid, prev, keys: {uid: sealed}}:
/// copies of the board's key, each signed and sealed by me for one reader.
/// The key in use gets copies only from someone who has one; a new key (the
/// first, or one for those who read the channel now) only from someone who
/// may edit, with a copy for themselves, and only in place of `prev`, the
/// one in use: of two apps making a new key at once, the second hears it
/// was too late (`stale`).
pub fn put_keys(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    let cid = a.c.int("id");
    st.limit(&format!("task-keys:{}", q.uid), 120, HOUR)?;
    let kid = str(q.get("kid"));
    if !is_b64(&kid, 16) {
        return fail(400, "Chave inválida.");
    }
    let Some(Value::Object(copies)) = q.get("keys").cloned() else {
        return fail(400, "Chave inválida.");
    };
    let current = current_kid(st, cid)?;
    let fresh = current.as_deref() != Some(kid.as_str());
    if fresh {
        may_edit(&a)?;
        if str(q.get("prev")) != current.clone().unwrap_or_default() {
            return Ok(json!({ "stale": true }));
        }
        if st
            .db
            .get(
                "SELECT 1 FROM task_keys WHERE channel_id = ? AND kid = ? LIMIT 1",
                params![cid, kid],
            )?
            .is_some()
        {
            return fail(409, "Essa chave já foi usada.");
        }
        if !copies.contains_key(&q.uid.to_string()) {
            return fail(400, "A chave nova precisa de uma cópia para quem a fez.");
        }
    } else if !holders(st, cid, &kid)?.contains(&q.uid) {
        return fail(403, "Só quem tem a chave do quadro pode passá-la adiante.");
    }
    let readers: HashSet<i64> = reader_ids(st, &a.c)?.into_iter().collect();
    let created = now();
    let mut added = Vec::new();
    st.db.tx(|| {
        if fresh {
            st.db.run(
                "INSERT INTO task_boards(channel_id, kid, created, created_by) VALUES(?, ?, ?, ?)
                 ON CONFLICT(channel_id) DO UPDATE SET kid = excluded.kid,
                   created = excluded.created, created_by = excluded.created_by, rekey = 0",
                params![cid, kid, created, q.uid],
            )?;
        }
        for (uid, sealed) in &copies {
            let Ok(uid) = param_int(uid) else {
                continue;
            };
            let sealed = str(Some(sealed));
            if !readers.contains(&uid) || !is_b64_text(&sealed, MAX_KEY_COPY) {
                continue;
            }
            let n = st.db.run(
                "INSERT INTO task_keys(channel_id, kid, user_id, sender_id, sealed, created)
                 VALUES(?, ?, ?, ?, ?, ?)
                 ON CONFLICT(channel_id, kid, user_id) DO NOTHING",
                params![cid, kid, uid, q.uid, sealed, created],
            )?;
            st.db.run(
                "DELETE FROM task_wants WHERE channel_id = ? AND user_id = ?",
                params![cid, uid],
            )?;
            if n > 0 {
                added.push(uid);
            }
        }
        Ok(())
    })?;
    let d = json!({ "channelId": cid, "kid": kid });
    if fresh {
        // Everyone opens the board again, with the new key (my other PCs
        // too; this one knows it by its id).
        st.emit_channel(&a.c, "TASKS_KEYS", &d, 0)?;
    } else {
        for uid in added.iter().filter(|u| **u != q.uid) {
            st.send(*uid, "TASKS_KEYS", &d);
        }
    }
    Ok(json!({ "kid": kid }))
}

/// Where a new item goes in `parent`: a task at the top of its column, as
/// Planner adds them; a column at the end.
fn new_position(st: &State, cid: i64, kind: &str, parent: &str) -> ApiResult<f64> {
    let (query, step) = if kind == "task" {
        (
            "SELECT MIN(position) AS p FROM task_items WHERE channel_id = ? AND kind = ? AND parent = ?",
            -1.0,
        )
    } else {
        (
            "SELECT MAX(position) AS p FROM task_items WHERE channel_id = ? AND kind = ? AND parent = ?",
            1.0,
        )
    };
    Ok(st
        .db
        .get(query, params![cid, kind, parent])?
        .and_then(|r| r.get("p").and_then(Value::as_f64))
        .map_or(0.0, |p| p + step))
}

fn count(st: &State, cid: i64, kind: &str) -> ApiResult<i64> {
    Ok(st
        .db
        .get(
            "SELECT COUNT(*) AS n FROM task_items WHERE channel_id = ? AND kind = ?",
            params![cid, kind],
        )?
        .map_or(0, |r| r.int("n")))
}

/// PUT /api/channels/{cid}/tasks/items/{iid} {kind, parent, e2e, base}: a
/// new column, task or settings (`base` 0), or a new version of one
/// (`base`: the version it was edited from). The envelope is sealed for
/// version `base` + 1 (the apps check that): edited meanwhile, the answer
/// is the item as it is now (`conflict`), for the app to apply its change
/// to it and try again; sealed with a key no longer in use, `rekey`.
pub fn put_item(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    may_edit(&a)?;
    let cid = a.c.int("id");
    st.limit_msg(&format!("task-edit:{}", q.uid), 120, MINUTE, TOO_FAST)?;
    let id = q.raw_param("iid").to_owned();
    let Some(b) = board_row(st, cid)? else {
        return Ok(json!({ "rekey": true }));
    };
    let kid = b.str("kid").to_owned();
    let env = q.get("e2e").cloned().unwrap_or(Value::Null);
    if !valid_envelope(&env, &kid) {
        let other_key = env
            .get("k")
            .and_then(Value::as_str)
            .is_some_and(|k| is_b64(k, 16) && k != kid);
        if other_key {
            return Ok(json!({ "rekey": true }));
        }
        return fail(400, INVALID);
    }
    let sealed = env.to_string();
    let size = sealed.len() as i64;
    let base = to_int(q.get("base"))?;
    let t = now();
    let row = match item_row(st, cid, &id)? {
        None => {
            if base != 0 {
                return fail(404, GONE);
            }
            let kind = str(q.get("kind"));
            let parent = str(q.get("parent"));
            match kind.as_str() {
                "board" if id == BOARD_ITEM && parent.is_empty() => {}
                "bucket" if is_b64(&id, 16) && parent.is_empty() => {
                    if count(st, cid, "bucket")? >= MAX_BUCKETS {
                        return fail(400, "Esse quadro já tem colunas demais (200).");
                    }
                }
                "task" if is_b64(&id, 16) => {
                    let column = item_row(st, cid, &parent)?;
                    if column.is_none_or(|c| c.str("kind") != "bucket") {
                        return fail(400, NO_COLUMN);
                    }
                    if count(st, cid, "task")? >= MAX_TASKS {
                        return fail(400, "Esse quadro já tem tarefas demais (5000).");
                    }
                }
                _ => return fail(400, INVALID),
            }
            if b.int("bytes") + size > MAX_BOARD_BYTES {
                return fail(400, FULL);
            }
            let position = new_position(st, cid, &kind, &parent)?;
            st.db.run(
                "INSERT INTO task_items(channel_id, id, kind, parent, position, rev, kid, sealed,
                   created, created_by, updated, updated_by)
                 VALUES(?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?)",
                params![
                    cid, id, kind, parent, position, kid, sealed, t, q.uid, t, q.uid
                ],
            )?;
            add_bytes(st, cid, size)?;
            item_row(st, cid, &id)?.unwrap_or_default()
        }
        Some(row) => {
            if row.int("rev") != base {
                return Ok(json!({ "conflict": item_json(&row) }));
            }
            let delta = size - row.str("sealed").len() as i64;
            if delta > 0 && b.int("bytes") + delta > MAX_BOARD_BYTES {
                return fail(400, FULL);
            }
            st.db.run(
                "UPDATE task_items SET rev = rev + 1, kid = ?, sealed = ?, updated = ?, updated_by = ?
                 WHERE channel_id = ? AND id = ?",
                params![kid, sealed, t, q.uid, cid, id],
            )?;
            add_bytes(st, cid, delta)?;
            item_row(st, cid, &id)?.unwrap_or_default()
        }
    };
    let item = item_json(&row);
    // To everyone, me included: my other PCs show it too (this one knows
    // it by its version).
    emit_items(st, &a.c, vec![item.clone()])?;
    Ok(json!({ "item": item }))
}

/// PUT /api/channels/{cid}/tasks/items/{iid}/place {parent, before}: a
/// task to another column or place in it, or a column to another place:
/// before item `before`, or at the end. The order is the server's (it is
/// not in the envelopes).
pub fn place_item(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    may_edit(&a)?;
    let cid = a.c.int("id");
    st.limit_msg(&format!("task-edit:{}", q.uid), 120, MINUTE, TOO_FAST)?;
    let id = q.raw_param("iid").to_owned();
    let Some(item) = item_row(st, cid, &id)? else {
        return fail(404, GONE);
    };
    let kind = item.str("kind").to_owned();
    let parent = match kind.as_str() {
        "task" => {
            let parent = str(q.get("parent"));
            let column = item_row(st, cid, &parent)?;
            if column.is_none_or(|c| c.str("kind") != "bucket") {
                return fail(400, NO_COLUMN);
            }
            parent
        }
        "bucket" => String::new(),
        _ => return fail(400, "Isso não muda de lugar."),
    };
    let before = str(q.get("before"));
    // The others in that column (or the columns), in order.
    let siblings: Vec<(String, f64)> = st
        .db
        .all(
            "SELECT id, position FROM task_items
              WHERE channel_id = ? AND kind = ? AND parent = ? AND id != ?
              ORDER BY position, id",
            params![cid, kind, parent, id],
        )?
        .iter()
        .map(|r| (r.str("id").to_owned(), position_of(r)))
        .collect();
    let at = siblings.iter().position(|(s, _)| *s == before);
    let mut moved = Vec::new();
    let position = match at {
        Some(i) => {
            let next = siblings[i].1;
            let prev = if i == 0 {
                next - 2.0
            } else {
                siblings[i - 1].1
            };
            let mid = (prev + next) / 2.0;
            if next - prev > 1e-6 && mid > prev && mid < next {
                mid
            } else {
                // No room between them left: the whole column again, one
                // apart, with this one in its place.
                let mut order: Vec<String> = siblings.iter().map(|(s, _)| s.clone()).collect();
                order.insert(i, id.clone());
                for (n, s) in order.iter().enumerate() {
                    if *s != id {
                        st.db.run(
                            "UPDATE task_items SET position = ? WHERE channel_id = ? AND id = ?",
                            params![n as f64, cid, s],
                        )?;
                        moved.push(json!({ "id": s, "parent": parent, "position": n as f64 }));
                    }
                }
                i as f64
            }
        }
        None => siblings.last().map_or(0.0, |(_, p)| p + 1.0),
    };
    st.db.run(
        "UPDATE task_items SET parent = ?, position = ? WHERE channel_id = ? AND id = ?",
        params![parent, position, cid, id],
    )?;
    moved.push(json!({ "id": id, "parent": parent, "position": position }));
    st.emit_channel(
        &a.c,
        "TASKS_PLACE",
        &json!({ "channelId": cid, "moved": moved }),
        0,
    )?;
    Ok(json!({ "moved": moved }))
}

/// DELETE /api/channels/{cid}/tasks/items/{iid}: a task, or a column with
/// its tasks.
pub fn delete_item(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    may_edit(&a)?;
    let cid = a.c.int("id");
    st.limit_msg(&format!("task-edit:{}", q.uid), 120, MINUTE, TOO_FAST)?;
    let id = q.raw_param("iid").to_owned();
    let Some(item) = item_row(st, cid, &id)? else {
        return Ok(json!({ "ids": [] }));
    };
    let mut gone = vec![id.clone()];
    let mut freed = item.str("sealed").len() as i64;
    match item.str("kind") {
        "board" => return fail(400, "As configurações do quadro não se apagam."),
        "bucket" => {
            for r in st.db.all(
                "SELECT id, LENGTH(sealed) AS n FROM task_items
                  WHERE channel_id = ? AND kind = 'task' AND parent = ?",
                params![cid, id],
            )? {
                gone.push(r.str("id").to_owned());
                freed += r.int("n");
            }
        }
        _ => {}
    }
    st.db.tx(|| {
        st.db.run(
            "DELETE FROM task_items WHERE channel_id = ? AND kind = 'task' AND parent = ?",
            params![cid, id],
        )?;
        st.db.run(
            "DELETE FROM task_items WHERE channel_id = ? AND id = ?",
            params![cid, id],
        )?;
        add_bytes(st, cid, -freed)
    })?;
    st.emit_channel(
        &a.c,
        "TASKS_DELETE",
        &json!({ "channelId": cid, "ids": gone }),
        0,
    )?;
    Ok(json!({ "ids": gone }))
}

/// PUT /api/channels/{cid}/tasks/reseal {kid, items: [{id, base, e2e}]}:
/// items sealed again with the key now in use, after it changed. One edited
/// meanwhile is left as it is (the app tries it again). Keys nothing is
/// sealed with any more go.
pub fn reseal(st: &mut State, q: &mut Req) -> ApiResult {
    let a = board_access(st, q)?;
    may_edit(&a)?;
    let cid = a.c.int("id");
    st.limit(&format!("task-reseal:{}", q.uid), 60, HOUR)?;
    let Some(kid) = current_kid(st, cid)? else {
        return Ok(json!({ "rekey": true }));
    };
    if str(q.get("kid")) != kid {
        return Ok(json!({ "rekey": true }));
    }
    let Some(Value::Array(list)) = q.get("items").cloned() else {
        return fail(400, "Tarefas inválidas.");
    };
    if list.len() > MAX_RESEAL {
        return fail(400, "Tarefas demais de uma vez.");
    }
    let t = now();
    let mut done = Vec::new();
    st.db.tx(|| {
        let mut delta = 0;
        for it in &list {
            let id = str(it.get("id"));
            let env = it.get("e2e").cloned().unwrap_or(Value::Null);
            let Some(row) = item_row(st, cid, &id)? else {
                continue;
            };
            if !valid_envelope(&env, &kid)
                || Some(row.int("rev")) != it.get("base").and_then(Value::as_i64)
            {
                continue;
            }
            let sealed = env.to_string();
            delta += sealed.len() as i64 - row.str("sealed").len() as i64;
            st.db.run(
                "UPDATE task_items SET rev = rev + 1, kid = ?, sealed = ?, updated = ?, updated_by = ?
                 WHERE channel_id = ? AND id = ?",
                params![kid, sealed, t, q.uid, cid, id],
            )?;
            done.push(id);
        }
        add_bytes(st, cid, delta)?;
        // The copies of keys no item is sealed with any more.
        st.db.run(
            "DELETE FROM task_keys WHERE channel_id = ? AND kid != ?
               AND kid NOT IN (SELECT kid FROM task_items WHERE channel_id = ?)",
            params![cid, kid, cid],
        )?;
        Ok(())
    })?;
    let mut items = Vec::new();
    for id in &done {
        if let Some(r) = item_row(st, cid, id)? {
            items.push(item_json(&r));
        }
    }
    emit_items(st, &a.c, items.clone())?;
    Ok(json!({ "items": items }))
}

/// A connection of `uid` just opened: the boards whose key in use they
/// have and someone else asked for, for their app to pass it on.
pub fn wanted_on_connect(st: &State, uid: i64) -> ApiResult<Vec<i64>> {
    Ok(ids(
        &st.db.all(
            "SELECT DISTINCT w.channel_id AS cid FROM task_keys k
               JOIN task_boards b ON b.channel_id = k.channel_id AND b.kid = k.kid
               JOIN task_wants w ON w.channel_id = k.channel_id AND w.user_id != ?
              WHERE k.user_id = ?",
            params![uid, uid],
        )?,
        "cid",
    ))
}

/// An account that goes: its copies of boards' keys and its asking go
/// with it. Each board whose key in use it had gets a new one from the
/// next editor who opens it, as for someone who left.
pub fn forget_user(db: &Db, uid: i64) -> ApiResult<()> {
    db.run(
        "UPDATE task_boards SET rekey = 1 WHERE channel_id IN
           (SELECT k.channel_id FROM task_keys k JOIN task_boards b
              ON b.channel_id = k.channel_id AND b.kid = k.kid WHERE k.user_id = ?)",
        params![uid],
    )?;
    db.run("DELETE FROM task_keys WHERE user_id = ?", params![uid])?;
    db.run("DELETE FROM task_wants WHERE user_id = ?", params![uid])?;
    Ok(())
}
