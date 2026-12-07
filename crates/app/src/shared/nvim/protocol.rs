//! Neovim MessagePack-RPC framing, key translation, and bootstrap Lua script.

use super::msgpack::{Value, encode};

/// A decoded MessagePack-RPC message.
#[derive(Clone, Debug, PartialEq)]
pub enum RpcMessage {
    Request {
        msgid: u64,
        method: String,
        params: Vec<Value>,
    },
    Response {
        msgid: u64,
        error: Value,
        result: Value,
    },
    Notification {
        method: String,
        params: Vec<Value>,
    },
}

impl RpcMessage {
    pub fn from_value(value: Value) -> Result<Self, String> {
        let Value::Array(mut items) = value else {
            return Err("RPC message is not an array".into());
        };
        if items.len() < 3 {
            return Err("RPC message too short".into());
        }
        let kind = items[0]
            .as_u64()
            .ok_or_else(|| "RPC message kind is not an integer".to_owned())?;
        match kind {
            0 if items.len() == 4 => {
                let msgid = items[1]
                    .as_u64()
                    .ok_or_else(|| "request msgid is not an integer".to_owned())?;
                let method = items[2]
                    .as_str()
                    .ok_or_else(|| "request method is not a string".to_owned())?
                    .to_owned();
                let Value::Array(params) = items.pop().unwrap() else {
                    return Err("request params is not an array".into());
                };
                Ok(Self::Request {
                    msgid,
                    method,
                    params,
                })
            }
            1 if items.len() == 4 => {
                let msgid = items[1]
                    .as_u64()
                    .ok_or_else(|| "response msgid is not an integer".to_owned())?;
                let result = items.pop().unwrap();
                let error = items.pop().unwrap();
                Ok(Self::Response {
                    msgid,
                    error,
                    result,
                })
            }
            2 if items.len() == 3 => {
                let method = items[1]
                    .as_str()
                    .ok_or_else(|| "notification method is not a string".to_owned())?
                    .to_owned();
                let Value::Array(params) = items.pop().unwrap() else {
                    return Err("notification params is not an array".into());
                };
                Ok(Self::Notification { method, params })
            }
            _ => Err(format!("unknown RPC message kind {kind}")),
        }
    }
}

/// Encodes a MessagePack-RPC request `[0, msgid, method, params]`.
pub fn encode_request(msgid: u64, method: &str, params: Vec<Value>) -> Vec<u8> {
    let mut out = Vec::new();
    encode(
        &Value::Array(vec![
            Value::Uint(0),
            Value::Uint(msgid),
            Value::from(method),
            Value::Array(params),
        ]),
        &mut out,
    );
    out
}

/// Encodes a MessagePack-RPC notification `[2, method, params]`.
pub fn encode_notification(method: &str, params: Vec<Value>) -> Vec<u8> {
    let mut out = Vec::new();
    encode(
        &Value::Array(vec![
            Value::Uint(2),
            Value::from(method),
            Value::Array(params),
        ]),
        &mut out,
    );
    out
}

/// Encodes `nvim_ui_attach(cols, rows, { ext_cmdline: true, ext_messages: true })`.
pub fn encode_ui_attach(msgid: u64, cols: u64, rows: u64) -> Vec<u8> {
    encode_request(
        msgid,
        "nvim_ui_attach",
        vec![
            Value::Uint(cols),
            Value::Uint(rows),
            Value::Map(vec![
                (Value::from("ext_cmdline"), Value::Bool(true)),
                (Value::from("ext_messages"), Value::Bool(true)),
                (Value::from("ext_linegrid"), Value::Bool(true)),
            ]),
        ],
    )
}

/// Encodes `nvim_buf_attach(0, false, {})`.
pub fn encode_buf_attach(msgid: u64) -> Vec<u8> {
    encode_request(
        msgid,
        "nvim_buf_attach",
        vec![Value::Uint(0), Value::Bool(false), Value::Map(Vec::new())],
    )
}

/// Encodes `nvim_input(keys)`.
pub fn encode_input(keys: &str) -> Vec<u8> {
    encode_notification("nvim_input", vec![Value::from(keys)])
}

/// Encodes `nvim_buf_set_lines(0, start, end, false, lines)`.
pub fn encode_buf_set_lines(msgid: u64, start: i64, end: i64, lines: &[String]) -> Vec<u8> {
    encode_request(
        msgid,
        "nvim_buf_set_lines",
        vec![
            Value::Uint(0),
            Value::Int(start),
            Value::Int(end),
            Value::Bool(false),
            Value::Array(lines.iter().map(|s| Value::from(s.as_str())).collect()),
        ],
    )
}

/// Encodes `nvim_win_set_cursor(0, [row_1based, col_0based])`.
pub fn encode_win_set_cursor(row_1based: u64, col_0based: u64) -> Vec<u8> {
    encode_notification(
        "nvim_win_set_cursor",
        vec![
            Value::Uint(0),
            Value::Array(vec![Value::Uint(row_1based), Value::Uint(col_0based)]),
        ],
    )
}

/// Encodes `nvim_exec_lua(code, args)`.
pub fn encode_exec_lua(msgid: u64, code: &str, args: Vec<Value>) -> Vec<u8> {
    encode_request(
        msgid,
        "nvim_exec_lua",
        vec![Value::from(code), Value::Array(args)],
    )
}

/// Encodes `_G.__refmd_set_cursor(row, col)`.
pub fn encode_set_cursor(msgid: u64, row: usize, col: usize) -> Vec<u8> {
    encode_exec_lua(
        msgid,
        "_G.__refmd_set_cursor(...)",
        vec![Value::Uint(row as u64), Value::Uint(col as u64)],
    )
}

/// Encodes a call to the bootstrap helper `_G.__refmd_apply_diff(start, end, lines, row, col)`
/// which updates only the changed line range and returns the resulting
/// `changedtick` so the bridge can ignore its own echo without race conditions.
pub fn encode_apply_diff(
    msgid: u64,
    start: usize,
    end: usize,
    lines: &[String],
    cursor: Option<(usize, usize)>,
) -> Vec<u8> {
    let cursor_val = match cursor {
        Some((row, col)) => Value::Array(vec![Value::Uint(row as u64), Value::Uint(col as u64)]),
        None => Value::Nil,
    };
    encode_exec_lua(
        msgid,
        "return _G.__refmd_apply_diff(...)",
        vec![
            Value::Uint(start as u64),
            Value::Uint(end as u64),
            Value::Array(lines.iter().map(|s| Value::from(s.as_str())).collect()),
            cursor_val,
        ],
    )
}

/// Bootstrap Lua installed once after Neovim starts.
///
/// Reports cursor, mode, and visual selection via `refmd_state` notifications,
/// and intercepts workbench-level Ex commands (`:w`, `:q`, `:vsp`, `:sp`,
/// `:bn`, `:bp`, `:bd`) via `refmd_action`.
pub const BOOTSTRAP_LUA: &str = r#"
vim.opt.ignorecase = true
vim.opt.smartcase = true
vim.opt.swapfile = false
vim.opt.backup = false
vim.opt.writebackup = false
vim.opt.undofile = false
vim.opt.buftype = "acwrite"
vim.bo.filetype = "markdown"
vim.g.mapleader = " "

local function notify_state()
  local mode = vim.api.nvim_get_mode().mode
  local pos = vim.api.nvim_win_get_cursor(0)
  local sel = nil
  if mode == "v" or mode == "V" or mode == "\22" then
    local v = vim.fn.getpos("v")
    sel = { v[2], v[3] - 1, pos[1], pos[2] }
  end
  vim.rpcnotify(0, "refmd_state", {
    mode = mode,
    line = pos[1] - 1,
    col = pos[2],
    selection = sel,
  })
end

_G.__refmd_applying = false

vim.api.nvim_buf_attach(0, false, {
  on_lines = function(_, buf, _, first, last, new_last)
    if _G.__refmd_applying then
      return
    end
    local lines = vim.api.nvim_buf_get_lines(buf, first, new_last, false)
    vim.rpcnotify(0, "refmd_lines", { first, last, lines })
  end,
})

_G.__refmd_apply_diff = function(start_line, end_line, replacement, cursor)
  _G.__refmd_applying = true
  local ok, err = pcall(vim.api.nvim_buf_set_lines, 0, start_line, end_line, false, replacement)
  _G.__refmd_applying = false
  if not ok then
    vim.rpcnotify(0, "refmd_error", { message = tostring(err) })
    return nil
  end
  if cursor ~= nil then
    local total = vim.api.nvim_buf_line_count(0)
    local row = math.max(1, math.min(cursor[1] + 1, total))
    local line_text = vim.api.nvim_buf_get_lines(0, row - 1, row, false)[1] or ""
    local col = math.max(0, math.min(cursor[2], #line_text))
    pcall(vim.api.nvim_win_set_cursor, 0, { row, col })
  end
  notify_state()
  return vim.api.nvim_buf_get_changedtick(0)
end

_G.__refmd_set_cursor = function(row, col)
  local total = vim.api.nvim_buf_line_count(0)
  local r = math.max(1, math.min(row + 1, total))
  local line_text = vim.api.nvim_buf_get_lines(0, r - 1, r, false)[1] or ""
  local c = math.max(0, math.min(col, #line_text))
  pcall(vim.api.nvim_win_set_cursor, 0, { r, c })
  notify_state()
end

local grp = vim.api.nvim_create_augroup("RefmdBridge", { clear = true })
vim.api.nvim_create_autocmd(
  { "CursorMoved", "CursorMovedI", "ModeChanged", "TextChanged", "TextChangedI" },
  { group = grp, callback = notify_state }
)
vim.api.nvim_create_autocmd("BufWriteCmd", {
  group = grp,
  callback = function()
    vim.bo.modified = false
    vim.rpcnotify(0, "refmd_action", { action = "save" })
  end,
})

local function action_cmd(name, action)
  pcall(vim.api.nvim_create_user_command, name, function()
    vim.rpcnotify(0, "refmd_action", { action = action })
  end, { bang = true })
end

vim.keymap.set("n", "<C-w>v", function() vim.rpcnotify(0, "refmd_action", { action = "vsplit" }) end)
vim.keymap.set("n", "<C-w>s", function() vim.rpcnotify(0, "refmd_action", { action = "hsplit" }) end)
vim.keymap.set("n", "<C-w>q", function() vim.rpcnotify(0, "refmd_action", { action = "close_pane" }) end)
vim.keymap.set("n", "<C-w>c", function() vim.rpcnotify(0, "refmd_action", { action = "close_pane" }) end)
vim.keymap.set("n", "<C-w>w", function() vim.rpcnotify(0, "refmd_action", { action = "next_pane" }) end)
vim.keymap.set("n", "<C-w>h", function() vim.rpcnotify(0, "refmd_action", { action = "focus_left" }) end)
vim.keymap.set("n", "<C-w>l", function() vim.rpcnotify(0, "refmd_action", { action = "focus_right" }) end)
vim.keymap.set("n", "<C-w>k", function() vim.rpcnotify(0, "refmd_action", { action = "focus_up" }) end)
vim.keymap.set("n", "<C-w>j", function() vim.rpcnotify(0, "refmd_action", { action = "focus_down" }) end)
vim.keymap.set("n", "gt", function() vim.rpcnotify(0, "refmd_action", { action = "next_tab" }) end)
vim.keymap.set("n", "gT", function() vim.rpcnotify(0, "refmd_action", { action = "prev_tab" }) end)
vim.keymap.set("n", "<leader>ff", function() vim.rpcnotify(0, "refmd_action", { action = "quick_open" }) end)
vim.keymap.set("n", "<leader>fg", function() vim.rpcnotify(0, "refmd_action", { action = "search_all" }) end)
vim.keymap.set("n", "<leader>e", function() vim.rpcnotify(0, "refmd_action", { action = "toggle_sidebar" }) end)

action_cmd("RefmdSave", "save")
notify_state()
"#;

/// Translates a GPUI `Keystroke` into Neovim's `nvim_input` notation.
/// Returns `None` for bare modifier presses that Neovim should not receive.
pub fn keystroke_to_nvim(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    platform: bool,
    shift: bool,
) -> Option<String> {
    // Let OS/app shortcuts (Cmd+C, Cmd+K, etc.) pass through to RefMD.
    if platform {
        return None;
    }
    let special = match key {
        "escape" => Some("Esc"),
        "enter" => Some("CR"),
        "backspace" => Some("BS"),
        "delete" => Some("Del"),
        "tab" => Some("Tab"),
        "space" => Some("Space"),
        "up" => Some("Up"),
        "down" => Some("Down"),
        "left" => Some("Left"),
        "right" => Some("Right"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        _ => None,
    };
    if let Some(name) = special {
        let mut mods = String::new();
        if control {
            mods.push_str("C-");
        }
        if alt {
            mods.push_str("M-");
        }
        if shift && !matches!(name, "Space") {
            mods.push_str("S-");
        }
        return Some(format!("<{mods}{name}>"));
    }
    if control || alt {
        let base = if key.len() == 1 {
            key
        } else {
            key_char.filter(|s| s.len() == 1)?
        };
        let mut mods = String::new();
        if control {
            mods.push_str("C-");
        }
        if alt {
            mods.push_str("M-");
        }
        return Some(format!("<{mods}{base}>"));
    }
    if let Some(text) = key_char
        && !text.is_empty()
    {
        if text == "<" {
            return Some("<LT>".into());
        }
        return Some(text.to_owned());
    }
    if key.len() == 1 {
        let c = if shift {
            key.to_ascii_uppercase()
        } else {
            key.to_owned()
        };
        if c == "<" {
            return Some("<LT>".into());
        }
        return Some(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::nvim::msgpack::decode_one;

    #[test]
    fn encodes_and_decodes_rpc_requests() {
        let raw = encode_ui_attach(1, 120, 40);
        let (val, len) = decode_one(&raw).unwrap().unwrap();
        assert_eq!(len, raw.len());
        let msg = RpcMessage::from_value(val).unwrap();
        match msg {
            RpcMessage::Request {
                msgid,
                method,
                params,
            } => {
                assert_eq!(msgid, 1);
                assert_eq!(method, "nvim_ui_attach");
                assert_eq!(params.len(), 3);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn translates_common_vim_keystrokes() {
        assert_eq!(
            keystroke_to_nvim("escape", None, false, false, false, false).as_deref(),
            Some("<Esc>")
        );
        assert_eq!(
            keystroke_to_nvim("w", None, true, false, false, false).as_deref(),
            Some("<C-w>")
        );
        assert_eq!(
            keystroke_to_nvim("a", Some("A"), false, false, false, true).as_deref(),
            Some("A")
        );
        assert_eq!(
            keystroke_to_nvim("<", Some("<"), false, false, false, true).as_deref(),
            Some("<LT>")
        );
        assert_eq!(
            keystroke_to_nvim("c", None, false, false, true, false),
            None
        );
    }
}
