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

/// Encodes `_G.__refmd_set_clipboard(text, keys)` to populate Neovim's
/// unnamed / `+` / `*` registers from the host system clipboard, optionally
/// running `keys` via `nvim_input` strictly after `setreg` completes.
pub fn encode_set_clipboard(msgid: u64, text: &str, keys: Option<&str>) -> Vec<u8> {
    let mut args = vec![Value::from(text)];
    if let Some(keys) = keys {
        args.push(Value::from(keys));
    }
    encode_exec_lua(msgid, "_G.__refmd_set_clipboard(...)", args)
}

/// Encodes `_G.__refmd_load_user_config(init_lua, plugins)` to register Pure
/// Lua plugin modules in `package.preload` and execute the user's `init.lua`.
pub fn encode_load_user_config(
    msgid: u64,
    init_lua: &str,
    plugins: &[(String, String)],
) -> Vec<u8> {
    let plugin_vals = plugins
        .iter()
        .map(|(name, code)| {
            Value::Array(vec![Value::from(name.as_str()), Value::from(code.as_str())])
        })
        .collect();
    encode_exec_lua(
        msgid,
        "_G.__refmd_load_user_config(...)",
        vec![Value::from(init_lua), Value::Array(plugin_vals)],
    )
}

/// Escapes literal text for `nvim_input` (turning `<` into `<LT>` and newlines
/// into `<CR>`).
pub fn escape_nvim_input(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("<LT>"),
            '\n' => out.push_str("<CR>"),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Computes an `nvim_input` key sequence representing the edit from `base`
/// (with byte cursor `cursor`) to `current` during an Insert session.
///
/// Returns `Some(keys)` when the edit is a contiguous backspace+insert around
/// `cursor`, so Neovim replays it as genuine typed Insert input (enabling `.`
/// dot-repeat, `Ctrl-v` block `I`/`A`, counted `10i-`, and `cgn`). Returns
/// `None` if the user made non-contiguous edits (e.g. mouse repositioning),
/// signaling the caller to fall back to `sync_text`.
pub fn insert_delta_to_nvim_input(base: &str, cursor: usize, current: &str) -> Option<String> {
    let cursor = cursor.min(base.len());
    if !base.is_char_boundary(cursor) {
        return None;
    }
    let suffix = &base[cursor..];
    if !current.ends_with(suffix) {
        return None;
    }
    let cur_prefix = &current[..current.len() - suffix.len()];
    let base_prefix = &base[..cursor];

    let common = base_prefix
        .char_indices()
        .zip(cur_prefix.char_indices())
        .take_while(|((_, a), (_, b))| a == b)
        .last()
        .map_or(0, |((i, a), _)| i + a.len_utf8());

    let deleted_chars = base_prefix[common..].chars().count();
    let inserted = &cur_prefix[common..];

    let mut out = String::new();
    for _ in 0..deleted_chars {
        out.push_str("<BS>");
    }
    out.push_str(&escape_nvim_input(inserted));
    Some(out)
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
    encode_apply_diff_with_input(msgid, start, end, lines, cursor, None)
}

/// Same as [`encode_apply_diff`], and also queues `after_input` via
/// `vim.api.nvim_input` strictly after `nvim_buf_set_lines` completes.
pub fn encode_apply_diff_with_input(
    msgid: u64,
    start: usize,
    end: usize,
    lines: &[String],
    cursor: Option<(usize, usize)>,
    after_input: Option<&str>,
) -> Vec<u8> {
    let cursor_val = match cursor {
        Some((row, col)) => Value::Array(vec![Value::Uint(row as u64), Value::Uint(col as u64)]),
        None => Value::Nil,
    };
    let input_val = match after_input {
        Some(keys) => Value::from(keys),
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
            input_val,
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
vim.opt.showcmd = true
vim.opt.buftype = "acwrite"
vim.bo.filetype = "markdown"
pcall(vim.api.nvim_buf_set_name, 0, "refmd://document.md")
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

_G.__refmd_apply_diff = function(start_line, end_line, replacement, cursor, after_input)
  local was_empty = (
    vim.api.nvim_buf_line_count(0) == 1
    and (vim.api.nvim_buf_get_lines(0, 0, 1, false)[1] or "") == ""
  )
  local saved_ul = nil
  if was_empty and start_line == 0 then
    saved_ul = vim.bo.undolevels
    vim.bo.undolevels = -1
  end
  _G.__refmd_applying = true
  local ok, err
  local total_before = vim.api.nvim_buf_line_count(0)
  if start_line < end_line and #replacement > 0 and end_line <= total_before then
    local last_old = vim.api.nvim_buf_get_lines(0, end_line - 1, end_line, false)[1] or ""
    ok, err = pcall(
      vim.api.nvim_buf_set_text,
      0,
      start_line,
      0,
      end_line - 1,
      #last_old,
      replacement
    )
  else
    ok, err = pcall(vim.api.nvim_buf_set_lines, 0, start_line, end_line, false, replacement)
  end
  _G.__refmd_applying = false
  if saved_ul ~= nil then
    vim.bo.undolevels = saved_ul
  end
  if not ok then
    vim.rpcnotify(0, "refmd_error", { message = tostring(err) })
    return nil
  end
  if cursor ~= nil and cursor ~= vim.NIL then
    local total = vim.api.nvim_buf_line_count(0)
    local row = math.max(1, math.min(cursor[1] + 1, total))
    local line_text = vim.api.nvim_buf_get_lines(0, row - 1, row, false)[1] or ""
    local col = math.max(0, math.min(cursor[2], #line_text))
    pcall(vim.api.nvim_win_set_cursor, 0, { row, col })
  end
  if after_input ~= nil and after_input ~= vim.NIL and after_input ~= "" then
    vim.api.nvim_input(after_input)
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

_G.__refmd_clipboard_lines = { "" }
_G.__refmd_clipboard_regtype = "v"
local function clipboard_copy(lines, regtype)
  _G.__refmd_clipboard_lines = lines or { "" }
  _G.__refmd_clipboard_regtype = regtype or "v"
  local text = table.concat(_G.__refmd_clipboard_lines, "\n")
  vim.rpcnotify(0, "refmd_clipboard_write", { text = text })
end
local function clipboard_paste()
  return { _G.__refmd_clipboard_lines, _G.__refmd_clipboard_regtype }
end
vim.g.clipboard = {
  name = "refmd",
  copy = { ["+"] = clipboard_copy, ["*"] = clipboard_copy },
  paste = { ["+"] = clipboard_paste, ["*"] = clipboard_paste },
  cache_enabled = 0,
}

_G.__refmd_set_clipboard = function(text, keys)
  local normalized = (text or ""):gsub("\r\n", "\n")
  local regtype = "v"
  local lines = vim.split(normalized, "\n", { plain = true })
  if normalized:sub(-1) == "\n" then
    regtype = "V"
    if #lines > 1 and lines[#lines] == "" then
      table.remove(lines)
    end
  end
  _G.__refmd_clipboard_lines = lines
  _G.__refmd_clipboard_regtype = regtype
  pcall(vim.fn.setreg, '"', lines, regtype)
  if keys ~= nil and keys ~= "" then
    vim.api.nvim_input(keys)
  end
end

local grp = vim.api.nvim_create_augroup("RefmdBridge", { clear = true })
vim.api.nvim_create_autocmd("TextYankPost", {
  group = grp,
  callback = function()
    local ev = vim.v.event
    if not ev or not ev.regcontents then
      return
    end
    local reg = ev.regname or ""
    if reg == "" or reg == "+" or reg == "*" then
      local text = table.concat(ev.regcontents, "\n")
      if ev.regtype == "V" then
        text = text .. "\n"
      end
      _G.__refmd_clipboard_lines = ev.regcontents
      _G.__refmd_clipboard_regtype = ev.regtype or "v"
      vim.rpcnotify(0, "refmd_clipboard_write", { text = text })
    end
  end,
})
vim.api.nvim_create_autocmd(
  { "CursorMoved", "CursorMovedI", "ModeChanged", "TextChanged", "TextChangedI" },
  { group = grp, callback = notify_state }
)
vim.on_key(function()
  vim.schedule(function()
    local m = vim.api.nvim_get_mode().mode
    if m == "v" or m == "V" or m == "\22" then
      notify_state()
    end
  end)
end, vim.api.nvim_create_namespace("refmd_visual_sync"))
vim.api.nvim_create_autocmd("BufWriteCmd", {
  group = grp,
  callback = function()
    vim.bo.modified = false
    vim.rpcnotify(0, "refmd_action", { action = "save" })
  end,
})
vim.keymap.set("n", "ZZ", function() vim.cmd("write") end)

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

_G.__refmd_load_user_config = function(init_lua, plugins)
  local compile = loadstring or load
  if type(plugins) == "table" then
    for _, entry in ipairs(plugins) do
      local name = entry[1]
      local code = entry[2]
      if type(name) == "string" and name ~= "" and type(code) == "string" then
        package.loaded[name] = nil
        package.preload[name] = function()
          local chunk, err = compile(code, "@" .. name .. ".lua")
          if not chunk then
            error(err)
          end
          return chunk()
        end
      end
    end
  end
  if type(init_lua) == "string" and init_lua:match("%S") then
    local chunk, err = compile(init_lua, "@init.lua")
    if not chunk then
      vim.rpcnotify(0, "refmd_error", { message = "init.lua: " .. tostring(err) })
    else
      local ok, run_err = pcall(chunk)
      if not ok then
        vim.rpcnotify(0, "refmd_error", { message = "init.lua: " .. tostring(run_err) })
      end
    end
  end
  notify_state()
end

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

    #[test]
    fn converts_insert_deltas_including_japanese_and_backspaces() {
        // Pure ASCII insertion at start
        assert_eq!(
            insert_delta_to_nvim_input("hello", 0, "say hello").as_deref(),
            Some("say ")
        );
        // Japanese IME commit + < escaping + newline
        assert_eq!(
            insert_delta_to_nvim_input("abc", 3, "abc日本語<tag>\n").as_deref(),
            Some("日本語<LT>tag><CR>")
        );
        // Backspace 2 chars then insert
        assert_eq!(
            insert_delta_to_nvim_input("hello world", 5, "hel!! world").as_deref(),
            Some("<BS><BS>!!")
        );
        // Non-contiguous edit (suffix mutated) falls back to None
        assert_eq!(
            insert_delta_to_nvim_input("hello world", 5, "hello X"),
            None
        );
    }
}
