use crate::model::pixel::Geometry;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const I3_IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const I3_IPC_MESSAGE_TYPE_GET_TREE: u32 = 4;

/// Queries Sway IPC `GET_TREE` and returns visible leaf window rectangles in front-to-back z-order.
///
/// Gracefully returns an empty list when `SWAYSOCK` is unset or IPC is unavailable.
pub fn query_visible_windows() -> Vec<Geometry> {
    let Ok(sock_path) = std::env::var("SWAYSOCK") else {
        return Vec::new();
    };
    if sock_path.is_empty() {
        return Vec::new();
    }
    let Ok(payload) = ipc_request(&sock_path, I3_IPC_MESSAGE_TYPE_GET_TREE, &[]) else {
        return Vec::new();
    };
    let Ok(text) = std::str::from_utf8(&payload) else {
        return Vec::new();
    };
    let Some(root) = parse_json(text) else {
        return Vec::new();
    };
    collect_visible_windows(&root)
}

fn ipc_request(sock_path: &str, msg_type: u32, payload: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut stream = UnixStream::connect(sock_path)?;
    let timeout = Some(Duration::from_millis(500));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;

    let mut req = Vec::with_capacity(14 + payload.len());
    req.extend_from_slice(I3_IPC_MAGIC);
    req.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    req.extend_from_slice(&msg_type.to_le_bytes());
    req.extend_from_slice(payload);
    stream.write_all(&req)?;

    let mut hdr = [0u8; 14];
    stream.read_exact(&mut hdr)?;
    if &hdr[0..6] != I3_IPC_MAGIC {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid sway ipc magic",
        ));
    }
    let len = u32::from_le_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn collect_visible_windows(root: &Json) -> Vec<Geometry> {
    let mut windows = Vec::new();
    let Some(outputs) = root.get("nodes").and_then(Json::as_array) else {
        return windows;
    };
    for out in outputs {
        if out.get("name").and_then(Json::as_str) == Some("__i3") {
            continue;
        }
        let active_ws_name = out.get("current_workspace").and_then(Json::as_str);
        let Some(ws_list) = out.get("nodes").and_then(Json::as_array) else {
            continue;
        };
        let active_ws = ws_list
            .iter()
            .find(|ws| {
                if let Some(target) = active_ws_name {
                    ws.get("name").and_then(Json::as_str) == Some(target)
                } else {
                    ws.get("visible").and_then(Json::as_bool) == Some(true)
                }
            })
            .or_else(|| ws_list.first());
        let Some(ws) = active_ws else {
            continue;
        };

        // Fullscreen window covers the entire output above floating and tiled nodes.
        let mut fullscreen = Vec::new();
        find_fullscreen(ws, &mut fullscreen);
        if !fullscreen.is_empty() {
            windows.extend(fullscreen);
            continue;
        }

        // Floating windows sit above tiled windows; last element in Sway's list is on top.
        if let Some(floating) = ws.get("floating_nodes").and_then(Json::as_array) {
            for node in floating.iter().rev() {
                collect_container(node, &mut windows);
            }
        }
        collect_container(ws, &mut windows);
    }
    windows
}

fn find_fullscreen(node: &Json, out: &mut Vec<Geometry>) {
    let is_fs = node
        .get("fullscreen_mode")
        .and_then(Json::as_i64)
        .unwrap_or(0)
        != 0;
    let node_type = node.get("type").and_then(Json::as_str).unwrap_or("");
    if is_fs && node_type != "workspace" && node_type != "output" && node_type != "root" {
        if let Some(win) = as_leaf_window(node) {
            out.push(win);
            return;
        }
        // Fullscreen container (e.g. tabbed group): descend into focused child.
        collect_container(node, out);
        return;
    }
    if let Some(children) = node.get("floating_nodes").and_then(Json::as_array) {
        for child in children.iter().rev() {
            find_fullscreen(child, out);
        }
    }
    if let Some(children) = node.get("nodes").and_then(Json::as_array) {
        let focused_id = first_focus_id(node);
        let layout = node.get("layout").and_then(Json::as_str).unwrap_or("");
        if (layout == "tabbed" || layout == "stacked") && focused_id.is_some() {
            if let Some(child) = children
                .iter()
                .find(|c| c.get("id").and_then(Json::as_i64) == focused_id)
            {
                find_fullscreen(child, out);
            }
        } else {
            for child in children {
                find_fullscreen(child, out);
            }
        }
    }
}

fn collect_container(node: &Json, out: &mut Vec<Geometry>) {
    if let Some(win) = as_leaf_window(node) {
        out.push(win);
        return;
    }
    let Some(children) = node.get("nodes").and_then(Json::as_array) else {
        return;
    };
    let layout = node.get("layout").and_then(Json::as_str).unwrap_or("");
    if layout == "tabbed" || layout == "stacked" {
        let focused_id = first_focus_id(node);
        if let Some(child) = focused_id
            .and_then(|id| {
                children
                    .iter()
                    .find(|c| c.get("id").and_then(Json::as_i64) == Some(id))
            })
            .or_else(|| children.first())
        {
            collect_container(child, out);
        }
    } else {
        for child in children {
            collect_container(child, out);
        }
    }
}

fn first_focus_id(node: &Json) -> Option<i64> {
    node.get("focus")
        .and_then(Json::as_array)
        .and_then(|arr| arr.first())
        .and_then(Json::as_i64)
}

fn as_leaf_window(node: &Json) -> Option<Geometry> {
    let has_nodes = node
        .get("nodes")
        .and_then(Json::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_floating = node
        .get("floating_nodes")
        .and_then(Json::as_array)
        .is_some_and(|a| !a.is_empty());
    if has_nodes || has_floating {
        return None;
    }
    let has_pid = node.get("pid").and_then(Json::as_i64).unwrap_or(0) > 0;
    let has_app_id = node.get("app_id").and_then(Json::as_str).is_some();
    let has_x11_win = node.get("window").and_then(Json::as_i64).is_some();
    if !has_pid && !has_app_id && !has_x11_win {
        return None;
    }
    let rect_obj = node.get("rect")?;
    let x = rect_obj.get("x").and_then(Json::as_i64)? as i32;
    let y = rect_obj.get("y").and_then(Json::as_i64)? as i32;
    let width = rect_obj.get("width").and_then(Json::as_i64)?;
    let height = rect_obj.get("height").and_then(Json::as_i64)?;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(Geometry {
        x,
        y,
        width: width as u32,
        height: height as u32,
    })
}

// --- Minimal zero-dependency JSON parser for Sway IPC responses ---

#[derive(Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(HashMap<String, Json>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Obj(m) => m.get(key),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Self::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

fn parse_json(input: &str) -> Option<Json> {
    let mut p = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    p.parse_value()
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_ws();
        match *self.bytes.get(self.pos)? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(Json::Str),
            b't' => self.expect_lit(b"true").map(|()| Json::Bool(true)),
            b'f' => self.expect_lit(b"false").map(|()| Json::Bool(false)),
            b'n' => self.expect_lit(b"null").map(|()| Json::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(Json::Num),
            _ => None,
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_object(&mut self) -> Option<Json> {
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Some(Json::Obj(map));
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return None;
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match *self.bytes.get(self.pos)? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(Json::Obj(map));
                }
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self) -> Option<Json> {
        self.pos += 1; // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Some(Json::Arr(arr));
        }
        loop {
            arr.push(self.parse_value()?);
            self.skip_ws();
            match *self.bytes.get(self.pos)? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(Json::Arr(arr));
                }
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(
                                self.bytes.get(self.pos..self.pos + 4)?,
                            )
                            .ok()?;
                            self.pos += 4;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                            {
                                let lo_hex = std::str::from_utf8(
                                    self.bytes.get(self.pos + 2..self.pos + 6)?,
                                )
                                .ok()?;
                                self.pos += 6;
                                let lo = u32::from_str_radix(lo_hex, 16).ok()?;
                                let full =
                                    0x10000 + (((code - 0xD800) << 10) | (lo - 0xDC00));
                                out.push(char::from_u32(full).unwrap_or('\u{FFFD}'));
                            } else {
                                out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return None,
                    }
                }
                c => {
                    let start = self.pos - 1;
                    if c < 0x80 {
                        out.push(c as char);
                    } else {
                        let width = if c & 0xE0 == 0xC0 {
                            2
                        } else if c & 0xF0 == 0xE0 {
                            3
                        } else {
                            4
                        };
                        let end = (start + width).min(self.bytes.len());
                        out.push_str(std::str::from_utf8(&self.bytes[start..end]).ok()?);
                        self.pos = end;
                    }
                }
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<i64> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let int_end = self.pos;
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while let Some(&b) = self.bytes.get(self.pos) {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(&b) = self.bytes.get(self.pos) {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        if int_end == self.pos {
            s.parse::<i64>().ok()
        } else {
            s.parse::<f64>().ok().map(|f| f as i64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_active_tab_and_floating_above_tiled() {
        let tree = r#"{
            "type": "root",
            "nodes": [{
                "type": "output",
                "name": "DP-1",
                "current_workspace": "2",
                "nodes": [{
                    "type": "workspace",
                    "name": "2",
                    "layout": "splith",
                    "floating_nodes": [{
                        "id": 99,
                        "type": "floating_con",
                        "layout": "none",
                        "pid": 123,
                        "app_id": "popup",
                        "foreign_toplevel_identifier": "float-id",
                        "rect": {"x": 200, "y": 200, "width": 400, "height": 300},
                        "nodes": [],
                        "floating_nodes": []
                    }],
                    "nodes": [{
                        "id": 10,
                        "type": "con",
                        "layout": "tabbed",
                        "focus": [12, 11],
                        "nodes": [
                            {
                                "id": 11,
                                "pid": 101,
                                "app_id": "hidden-tab",
                                "foreign_toplevel_identifier": "id-11",
                                "rect": {"x": 0, "y": 30, "width": 1920, "height": 1050},
                                "nodes": [],
                                "floating_nodes": []
                            },
                            {
                                "id": 12,
                                "pid": 102,
                                "app_id": "active-tab",
                                "foreign_toplevel_identifier": "id-12",
                                "rect": {"x": 0, "y": 30, "width": 1920, "height": 1050},
                                "nodes": [],
                                "floating_nodes": []
                            }
                        ],
                        "floating_nodes": []
                    }]
                }]
            }]
        }"#;
        let json = parse_json(tree).unwrap();
        let wins = collect_visible_windows(&json);
        assert_eq!(wins.len(), 2);
        assert_eq!(
            wins[0],
            Geometry {
                x: 200,
                y: 200,
                width: 400,
                height: 300
            }
        );
        assert_eq!(
            wins[1],
            Geometry {
                x: 0,
                y: 30,
                width: 1920,
                height: 1050
            }
        );
    }
}
