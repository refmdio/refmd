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

/// Encodes a MessagePack-RPC response `[1, msgid, error, result]`.
pub fn encode_response(msgid: u64, error: Value, result: Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode(
        &Value::Array(vec![Value::Uint(1), Value::Uint(msgid), error, result]),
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

/// Encodes `nvim_ui_try_resize(cols, rows)`.
pub fn encode_ui_try_resize(msgid: u64, cols: u64, rows: u64) -> Vec<u8> {
    encode_request(
        msgid,
        "nvim_ui_try_resize",
        vec![Value::Uint(cols), Value::Uint(rows)],
    )
}

/// Encodes `_G.__refmd_set_display_lines(enabled)` to tell Neovim whether the
/// host editor resolves wrapped display-line motions (`gj`, `gk`, `g0`, `g^`,
/// `g$`, `gm`) via `rpcrequest`.
pub fn encode_set_display_lines(msgid: u64, enabled: bool) -> Vec<u8> {
    encode_exec_lua(
        msgid,
        "_G.__refmd_set_display_lines(...)",
        vec![Value::Bool(enabled)],
    )
}

/// Encodes `nvim_input(keys)`.
pub fn encode_input(keys: &str) -> Vec<u8> {
    encode_notification("nvim_input", vec![Value::from(keys)])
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
/// which updates only the changed line range, returns the resulting `changedtick`,
/// and optionally queues `after_input` via `vim.api.nvim_input` strictly after
/// `nvim_buf_set_lines` completes.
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

/// Encodes `_G.__refmd_switch_buffer(doc_key, start, end, lines, cursor)` so
/// each open document keeps its own Neovim buffer (undo tree, marks, jumplist).
pub fn encode_switch_buffer(
    msgid: u64,
    doc_key: &str,
    diff: Option<(usize, usize, &[String])>,
    cursor: Option<(usize, usize)>,
) -> Vec<u8> {
    let (start_val, end_val, lines_val) = match diff {
        Some((start, end, lines)) => (
            Value::Uint(start as u64),
            Value::Uint(end as u64),
            Value::Array(lines.iter().map(|s| Value::from(s.as_str())).collect()),
        ),
        None => (Value::Nil, Value::Nil, Value::Nil),
    };
    let cursor_val = match cursor {
        Some((row, col)) => Value::Array(vec![Value::Uint(row as u64), Value::Uint(col as u64)]),
        None => Value::Nil,
    };
    encode_exec_lua(
        msgid,
        "return _G.__refmd_switch_buffer(...)",
        vec![
            Value::from(doc_key),
            start_val,
            end_val,
            lines_val,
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
vim.opt.hlsearch = true
vim.opt.incsearch = true
vim.opt.inccommand = "nosplit"
vim.opt.wrap = true
vim.opt.linebreak = true
vim.opt.swapfile = false
vim.opt.backup = false
vim.opt.writebackup = false
vim.opt.undofile = false
vim.opt.showcmd = true
vim.opt.buftype = "acwrite"
vim.bo.filetype = "markdown"
pcall(vim.api.nvim_buf_set_name, 0, "refmd://document.md")
vim.g.mapleader = " "

local function collect_search_matches(cur_row)
  local cmdtype = vim.fn.getcmdtype()
  local pat = nil
  if cmdtype == "/" or cmdtype == "?" then
    pat = vim.fn.getcmdline()
  elseif vim.v.hlsearch == 1 then
    pat = vim.fn.getreg("/")
  end
  if not pat or pat == "" then
    return nil
  end
  local total = vim.api.nvim_buf_line_count(0)
  local first_row = math.max(1, cur_row - 120)
  local last_row = math.min(total, cur_row + 120)
  local lines = vim.api.nvim_buf_get_lines(0, first_row - 1, last_row, false)
  local matches = {}
  for idx, text in ipairs(lines) do
    local col = 0
    local guard = 0
    while col < #text and guard < 64 and #matches < 200 do
      guard = guard + 1
      local ok, res = pcall(vim.fn.matchstrpos, text, pat, col)
      if not ok or type(res) ~= "table" then
        break
      end
      local s, e = res[2], res[3]
      if not s or s < 0 then
        break
      end
      if e > s then
        table.insert(matches, { first_row + idx - 2, s, e })
        col = e
      else
        local nxt = vim.fn.byteidx(text, vim.fn.charidx(text, s) + 1)
        if nxt <= s then
          break
        end
        col = nxt
      end
    end
    if #matches >= 200 then
      break
    end
  end
  return matches
end

local function notify_state()
  local mode = vim.api.nvim_get_mode().mode
  local pos = vim.api.nvim_win_get_cursor(0)
  local sel = nil
  if mode == "v" or mode == "V" or mode == "\22" then
    local v = vim.fn.getpos("v")
    sel = { v[2], v[3] - 1, pos[1], pos[2] }
  end
  local search = collect_search_matches(pos[1])
  vim.rpcnotify(0, "refmd_state", {
    mode = mode,
    line = pos[1] - 1,
    col = pos[2],
    selection = sel,
    search = search,
  })
end

_G.__refmd_applying = false
_G.__refmd_buffers = {}
_G.__refmd_active_doc = nil

local function attach_buf(buf)
  vim.bo[buf].buftype = "acwrite"
  vim.bo[buf].filetype = "markdown"
  vim.bo[buf].swapfile = false
  vim.api.nvim_buf_attach(buf, false, {
    on_lines = function(_, b, _, first, last, new_last)
      if _G.__refmd_applying or b ~= vim.api.nvim_get_current_buf() then
        return
      end
      local lines = vim.api.nvim_buf_get_lines(b, first, new_last, false)
      vim.rpcnotify(0, "refmd_lines", { first, last, lines })
    end,
  })
end

attach_buf(vim.api.nvim_get_current_buf())

_G.__refmd_switch_buffer = function(doc_key, start_line, end_line, replacement, cursor)
  local buf = _G.__refmd_buffers[doc_key]
  if not buf or not vim.api.nvim_buf_is_valid(buf) then
    if _G.__refmd_active_doc == nil then
      buf = vim.api.nvim_get_current_buf()
    else
      buf = vim.api.nvim_create_buf(true, false)
      attach_buf(buf)
    end
    pcall(vim.api.nvim_buf_set_name, buf, "refmd://" .. tostring(doc_key) .. ".md")
    _G.__refmd_buffers[doc_key] = buf
  end
  _G.__refmd_active_doc = doc_key
  if vim.api.nvim_get_current_buf() ~= buf then
    vim.api.nvim_set_current_buf(buf)
  end
  if replacement ~= nil and replacement ~= vim.NIL then
    return _G.__refmd_apply_diff(start_line, end_line, replacement, cursor, nil)
  end
  if cursor ~= nil and cursor ~= vim.NIL then
    local total = vim.api.nvim_buf_line_count(0)
    local row = math.max(1, math.min(cursor[1] + 1, total))
    local line_text = vim.api.nvim_buf_get_lines(0, row - 1, row, false)[1] or ""
    local col = math.max(0, math.min(cursor[2], #line_text))
    pcall(vim.api.nvim_win_set_cursor, 0, { row, col })
  end
  notify_state()
  return vim.api.nvim_buf_get_changedtick(0)
end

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
  { "CursorMoved", "CursorMovedI", "ModeChanged", "TextChanged", "TextChangedI", "CmdlineChanged" },
  { group = grp, callback = notify_state }
)
vim.api.nvim_create_autocmd("CmdlineLeave", {
  group = grp,
  callback = function()
    vim.schedule(notify_state)
  end,
})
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

_G.__refmd_has_display_lines = false
_G.__refmd_set_display_lines = function(enabled)
  _G.__refmd_has_display_lines = enabled == true
end

local function refmd_stdio_chan()
  for _, ch in ipairs(vim.api.nvim_list_chans()) do
    if ch.stream == "stdio" then
      return ch.id
    end
  end
  return 1
end

_G.__refmd_display_motion = function(motion, motion_kind, fallback_keys)
  local count = vim.v.count1
  local mode = vim.api.nvim_get_mode().mode
  if _G.__refmd_has_display_lines then
    local pos = vim.api.nvim_win_get_cursor(0)
    local ok, res = pcall(vim.rpcrequest, refmd_stdio_chan(), "refmd_display_motion", {
      motion = motion,
      count = count,
      mode = mode,
      line = pos[1] - 1,
      col = pos[2],
    })
    if ok and type(res) == "table" and type(res[1]) == "number" and type(res[2]) == "number" then
      local total = vim.api.nvim_buf_line_count(0)
      local target_row = math.max(1, math.min(res[1] + 1, total))
      local line_text = vim.api.nvim_buf_get_lines(0, target_row - 1, target_row, false)[1] or ""
      local target_col = math.max(0, math.min(res[2], #line_text))
      if mode == "no" then
        if motion_kind == "inclusive" and #line_text > 0 then
          vim.cmd("normal! v")
        elseif motion_kind == "linewise" then
          vim.cmd("normal! V")
        end
      end
      pcall(vim.api.nvim_win_set_cursor, 0, { target_row, target_col })
      notify_state()
      return
    end
  end
  local prefix = count > 1 and tostring(count) or ""
  if mode == "no" and motion_kind == "inclusive" then
    vim.cmd("normal! v" .. prefix .. fallback_keys)
  elseif mode == "no" and motion_kind == "linewise" then
    vim.cmd("normal! V" .. prefix .. fallback_keys)
  else
    vim.cmd("normal! " .. prefix .. fallback_keys)
  end
  notify_state()
end

local display_motions = {
  { { "gj", "g<Down>", "<Plug>(refmd-gj)" }, "down", "exclusive", "gj" },
  { { "gk", "g<Up>", "<Plug>(refmd-gk)" }, "up", "exclusive", "gk" },
  { { "g0", "g<Home>", "<Plug>(refmd-g0)" }, "home", "exclusive", "g0" },
  { { "g^", "<Plug>(refmd-g^)" }, "first_non_blank", "exclusive", "g^" },
  { { "g$", "g<End>", "<Plug>(refmd-g$)" }, "end", "inclusive", "g$" },
  { { "gm", "<Plug>(refmd-gm)" }, "middle", "exclusive", "gm" },
  { { "H", "<Plug>(refmd-H)" }, "viewport_top", "linewise", "H" },
  { { "M", "<Plug>(refmd-M)" }, "viewport_middle", "linewise", "M" },
  { { "L", "<Plug>(refmd-L)" }, "viewport_bottom", "linewise", "L" },
}
for _, spec in ipairs(display_motions) do
  local keys, motion, motion_kind, fallback = spec[1], spec[2], spec[3], spec[4]
  for _, lhs in ipairs(keys) do
    vim.keymap.set({ "n", "x", "o" }, lhs, function()
      _G.__refmd_display_motion(motion, motion_kind, fallback)
    end, { silent = true })
  end
end

local function editor_action(name, count)
  vim.rpcnotify(0, "refmd_editor_action", { action = name, count = count or 1 })
end

vim.keymap.set({ "n", "x" }, "zz", function()
  pcall(vim.cmd, "normal! zz")
  editor_action("scroll_center", 1)
end, { silent = true })
vim.keymap.set({ "n", "x" }, "zt", function()
  pcall(vim.cmd, "normal! zt")
  editor_action("scroll_top", 1)
end, { silent = true })
vim.keymap.set({ "n", "x" }, "zb", function()
  pcall(vim.cmd, "normal! zb")
  editor_action("scroll_bottom", 1)
end, { silent = true })
vim.keymap.set({ "n", "x" }, "<C-e>", function()
  local c = vim.v.count1
  pcall(vim.cmd, "normal! " .. tostring(c) .. "\5")
  editor_action("scroll_down_lines", c)
end, { silent = true })
vim.keymap.set({ "n", "x" }, "<C-y>", function()
  local c = vim.v.count1
  pcall(vim.cmd, "normal! " .. tostring(c) .. "\25")
  editor_action("scroll_up_lines", c)
end, { silent = true })
vim.keymap.set("n", "za", function() editor_action("fold_toggle", 1) end, { silent = true })
vim.keymap.set("n", "zo", function() editor_action("fold_open", 1) end, { silent = true })
vim.keymap.set("n", "zc", function() editor_action("fold_close", 1) end, { silent = true })
vim.keymap.set("n", "zR", function() editor_action("fold_open_all", 1) end, { silent = true })
vim.keymap.set("n", "zM", function() editor_action("fold_close_all", 1) end, { silent = true })

vim.notify = function(msg, _level, _opts)
  if msg ~= nil then
    vim.rpcnotify(0, "refmd_notify", { message = tostring(msg) })
  end
end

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
action_cmd("RefmdClose", "close_pane")
action_cmd("RefmdSaveClose", "save_and_close")
action_cmd("RefmdVsplit", "vsplit")
action_cmd("RefmdHsplit", "hsplit")
action_cmd("RefmdNextTab", "next_tab")
action_cmd("RefmdPrevTab", "prev_tab")

local cmd_aliases = {
  q = "RefmdClose",
  quit = "RefmdClose",
  qa = "RefmdClose",
  qall = "RefmdClose",
  bd = "RefmdClose",
  bdelete = "RefmdClose",
  wq = "RefmdSaveClose",
  x = "RefmdSaveClose",
  xit = "RefmdSaveClose",
  vsp = "RefmdVsplit",
  vsplit = "RefmdVsplit",
  sp = "RefmdHsplit",
  split = "RefmdHsplit",
  bn = "RefmdNextTab",
  bnext = "RefmdNextTab",
  bp = "RefmdPrevTab",
  bprevious = "RefmdPrevTab",
  bprev = "RefmdPrevTab",
}
for lhs, rhs in pairs(cmd_aliases) do
  vim.keymap.set("ca", lhs, function()
    if vim.fn.getcmdtype() == ":" and vim.fn.getcmdline() == lhs then
      return rhs
    end
    return lhs
  end, { expr = true })
end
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
        "insert" => Some("Insert"),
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
        "f1" => Some("F1"),
        "f2" => Some("F2"),
        "f3" => Some("F3"),
        "f4" => Some("F4"),
        "f5" => Some("F5"),
        "f6" => Some("F6"),
        "f7" => Some("F7"),
        "f8" => Some("F8"),
        "f9" => Some("F9"),
        "f10" => Some("F10"),
        "f11" => Some("F11"),
        "f12" => Some("F12"),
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
        // Prefer shifted symbol `key_char` when available (e.g. `^`, `_`, `]`),
        // otherwise use the base key and preserve explicit `S-` for letters.
        let (base, include_shift) = if shift
            && let Some(ch) = key_char.filter(|s| s.len() == 1)
            && !ch.chars().next().unwrap().is_ascii_alphabetic()
        {
            (ch, false)
        } else if key.len() == 1 {
            (key, shift)
        } else {
            let ch = key_char.filter(|s| s.len() == 1)?;
            (
                ch,
                shift && ch.chars().next().unwrap().is_ascii_alphabetic(),
            )
        };
        let base_str = if base == "<" { "LT" } else { base };
        let mut mods = String::new();
        if control {
            mods.push_str("C-");
        }
        if alt {
            mods.push_str("M-");
        }
        if include_shift {
            mods.push_str("S-");
        }
        return Some(format!("<{mods}{base_str}>"));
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
    use rstest::rstest;

    use super::*;
    use crate::msgpack::decode_one;

    fn decode_rpc(raw: &[u8]) -> RpcMessage {
        let (val, len) = decode_one(raw).unwrap().unwrap();
        assert_eq!(len, raw.len());
        RpcMessage::from_value(val).unwrap()
    }

    #[test]
    fn encodes_and_decodes_rpc_requests() {
        let msg = decode_rpc(&encode_ui_attach(1, 120, 40));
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
    fn encodes_and_decodes_all_rpc_helpers() {
        // Response (success and error).
        let ok_resp = decode_rpc(&encode_response(7, Value::Nil, Value::Uint(42)));
        assert_eq!(
            ok_resp,
            RpcMessage::Response {
                msgid: 7,
                error: Value::Nil,
                result: Value::Uint(42),
            }
        );
        let err_resp = decode_rpc(&encode_response(8, Value::from("boom"), Value::Nil));
        assert_eq!(
            err_resp,
            RpcMessage::Response {
                msgid: 8,
                error: Value::from("boom"),
                result: Value::Nil,
            }
        );

        // Notification (nvim_input).
        let input_msg = decode_rpc(&encode_input("ggVG"));
        assert_eq!(
            input_msg,
            RpcMessage::Notification {
                method: "nvim_input".into(),
                params: vec![Value::from("ggVG")],
            }
        );

        // UI resize.
        let resize = decode_rpc(&encode_ui_try_resize(2, 100, 30));
        assert_eq!(
            resize,
            RpcMessage::Request {
                msgid: 2,
                method: "nvim_ui_try_resize".into(),
                params: vec![Value::Uint(100), Value::Uint(30)],
            }
        );

        // Display lines toggle.
        let dl = decode_rpc(&encode_set_display_lines(3, true));
        assert_eq!(
            dl,
            RpcMessage::Request {
                msgid: 3,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("_G.__refmd_set_display_lines(...)"),
                    Value::Array(vec![Value::Bool(true)]),
                ],
            }
        );

        // Set cursor.
        let cur = decode_rpc(&encode_set_cursor(4, 12, 5));
        assert_eq!(
            cur,
            RpcMessage::Request {
                msgid: 4,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("_G.__refmd_set_cursor(...)"),
                    Value::Array(vec![Value::Uint(12), Value::Uint(5)]),
                ],
            }
        );

        // Clipboard with and without keys.
        let clip_no_keys = decode_rpc(&encode_set_clipboard(5, "hello", None));
        assert_eq!(
            clip_no_keys,
            RpcMessage::Request {
                msgid: 5,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("_G.__refmd_set_clipboard(...)"),
                    Value::Array(vec![Value::from("hello")]),
                ],
            }
        );
        let clip_with_keys = decode_rpc(&encode_set_clipboard(6, "hello", Some("\"+p")));
        assert_eq!(
            clip_with_keys,
            RpcMessage::Request {
                msgid: 6,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("_G.__refmd_set_clipboard(...)"),
                    Value::Array(vec![Value::from("hello"), Value::from("\"+p")]),
                ],
            }
        );

        // User config loading.
        let plugins = vec![("my_mod".into(), "return 1".into())];
        let cfg = decode_rpc(&encode_load_user_config(
            9,
            "vim.opt.number = true",
            &plugins,
        ));
        assert_eq!(
            cfg,
            RpcMessage::Request {
                msgid: 9,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("_G.__refmd_load_user_config(...)"),
                    Value::Array(vec![
                        Value::from("vim.opt.number = true"),
                        Value::Array(vec![Value::Array(vec![
                            Value::from("my_mod"),
                            Value::from("return 1"),
                        ])]),
                    ]),
                ],
            }
        );

        // apply_diff_with_input: with and without cursor/input.
        let lines = vec!["a".into(), "b".into()];
        let diff_full = decode_rpc(&encode_apply_diff_with_input(
            10,
            1,
            3,
            &lines,
            Some((2, 4)),
            Some("i"),
        ));
        assert_eq!(
            diff_full,
            RpcMessage::Request {
                msgid: 10,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("return _G.__refmd_apply_diff(...)"),
                    Value::Array(vec![
                        Value::Uint(1),
                        Value::Uint(3),
                        Value::Array(vec![Value::from("a"), Value::from("b")]),
                        Value::Array(vec![Value::Uint(2), Value::Uint(4)]),
                        Value::from("i"),
                    ]),
                ],
            }
        );
        let diff_min = decode_rpc(&encode_apply_diff_with_input(11, 0, 1, &[], None, None));
        assert_eq!(
            diff_min,
            RpcMessage::Request {
                msgid: 11,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("return _G.__refmd_apply_diff(...)"),
                    Value::Array(vec![
                        Value::Uint(0),
                        Value::Uint(1),
                        Value::Array(vec![]),
                        Value::Nil,
                        Value::Nil,
                    ]),
                ],
            }
        );

        // switch_buffer: with diff+cursor and without.
        let sw_full = decode_rpc(&encode_switch_buffer(
            12,
            "doc-1",
            Some((0, 2, &lines)),
            Some((0, 0)),
        ));
        assert_eq!(
            sw_full,
            RpcMessage::Request {
                msgid: 12,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("return _G.__refmd_switch_buffer(...)"),
                    Value::Array(vec![
                        Value::from("doc-1"),
                        Value::Uint(0),
                        Value::Uint(2),
                        Value::Array(vec![Value::from("a"), Value::from("b")]),
                        Value::Array(vec![Value::Uint(0), Value::Uint(0)]),
                    ]),
                ],
            }
        );
        let sw_min = decode_rpc(&encode_switch_buffer(13, "doc-2", None, None));
        assert_eq!(
            sw_min,
            RpcMessage::Request {
                msgid: 13,
                method: "nvim_exec_lua".into(),
                params: vec![
                    Value::from("return _G.__refmd_switch_buffer(...)"),
                    Value::Array(vec![
                        Value::from("doc-2"),
                        Value::Nil,
                        Value::Nil,
                        Value::Nil,
                        Value::Nil,
                    ]),
                ],
            }
        );
    }

    #[test]
    fn decodes_redraw_ui_event_notifications() {
        let redraw_events = vec![
            Value::Array(vec![
                Value::from("grid_resize"),
                Value::Array(vec![Value::Uint(1), Value::Uint(80), Value::Uint(24)]),
            ]),
            Value::Array(vec![
                Value::from("grid_line"),
                Value::Array(vec![
                    Value::Uint(1),
                    Value::Uint(0),
                    Value::Uint(0),
                    Value::Array(vec![
                        Value::Array(vec![Value::from("漢"), Value::Uint(5), Value::Uint(1)]),
                        Value::Array(vec![Value::from("")]),
                        Value::Array(vec![Value::from(" "), Value::Uint(0), Value::Uint(3)]),
                    ]),
                    Value::Bool(false),
                ]),
            ]),
            Value::Array(vec![
                Value::from("grid_clear"),
                Value::Array(vec![Value::Uint(1)]),
            ]),
            Value::Array(vec![
                Value::from("grid_cursor_goto"),
                Value::Array(vec![Value::Uint(1), Value::Uint(2), Value::Uint(4)]),
            ]),
            Value::Array(vec![
                Value::from("grid_scroll"),
                Value::Array(vec![
                    Value::Uint(1),
                    Value::Uint(0),
                    Value::Uint(24),
                    Value::Uint(0),
                    Value::Uint(80),
                    Value::Int(-1),
                    Value::Uint(0),
                ]),
            ]),
            Value::Array(vec![
                Value::from("mode_info_set"),
                Value::Array(vec![Value::Bool(true), Value::Array(vec![])]),
            ]),
            Value::Array(vec![
                Value::from("mode_change"),
                Value::Array(vec![Value::from("insert"), Value::Uint(1)]),
            ]),
            Value::Array(vec![
                Value::from("cmdline_show"),
                Value::Array(vec![
                    Value::Array(vec![Value::Array(vec![Value::Uint(0), Value::from("wq")])]),
                    Value::Uint(2),
                    Value::from(":"),
                    Value::from(""),
                    Value::Uint(0),
                    Value::Uint(1),
                ]),
            ]),
            Value::Array(vec![
                Value::from("cmdline_hide"),
                Value::Array(vec![Value::Uint(1)]),
            ]),
            Value::Array(vec![
                Value::from("msg_show"),
                Value::Array(vec![
                    Value::from("echomsg"),
                    Value::Array(vec![Value::Array(vec![
                        Value::Uint(0),
                        Value::from("Saved"),
                    ])]),
                    Value::Bool(false),
                ]),
            ]),
            Value::Array(vec![Value::from("flush"), Value::Array(vec![])]),
        ];
        let raw = encode_notification("redraw", redraw_events.clone());
        let decoded = decode_rpc(&raw);
        assert_eq!(
            decoded,
            RpcMessage::Notification {
                method: "redraw".into(),
                params: redraw_events,
            }
        );
    }

    #[rstest]
    #[case::not_array(Value::Uint(1), "not an array")]
    #[case::too_short(Value::Array(vec![Value::Uint(2), Value::from("m")]), "too short")]
    #[case::kind_not_int(
        Value::Array(vec![Value::from("bad"), Value::Uint(1), Value::from("m")]),
        "kind is not an integer"
    )]
    #[case::req_wrong_len(
        Value::Array(vec![Value::Uint(0), Value::Uint(1), Value::from("m")]),
        "unknown RPC message kind"
    )]
    #[case::req_bad_msgid(
        Value::Array(vec![Value::Uint(0), Value::from("x"), Value::from("m"), Value::Array(vec![])]),
        "request msgid"
    )]
    #[case::req_bad_method(
        Value::Array(vec![Value::Uint(0), Value::Uint(1), Value::Uint(9), Value::Array(vec![])]),
        "request method"
    )]
    #[case::req_bad_params(
        Value::Array(vec![Value::Uint(0), Value::Uint(1), Value::from("m"), Value::Nil]),
        "request params"
    )]
    #[case::resp_wrong_len(
        Value::Array(vec![Value::Uint(1), Value::Uint(1), Value::Nil]),
        "unknown RPC message kind"
    )]
    #[case::resp_bad_msgid(
        Value::Array(vec![Value::Uint(1), Value::from("x"), Value::Nil, Value::Nil]),
        "response msgid"
    )]
    #[case::notif_wrong_len(
        Value::Array(vec![Value::Uint(2), Value::from("m"), Value::Array(vec![]), Value::Nil]),
        "unknown RPC message kind"
    )]
    #[case::notif_bad_method(
        Value::Array(vec![Value::Uint(2), Value::Uint(5), Value::Array(vec![])]),
        "notification method"
    )]
    #[case::notif_bad_params(
        Value::Array(vec![Value::Uint(2), Value::from("m"), Value::Nil]),
        "notification params"
    )]
    #[case::unknown_kind(
        Value::Array(vec![Value::Uint(9), Value::Uint(1), Value::Nil]),
        "unknown RPC message kind"
    )]
    fn rejects_malformed_rpc_messages(#[case] value: Value, #[case] expected_substr: &str) {
        let err = RpcMessage::from_value(value).unwrap_err();
        assert!(
            err.contains(expected_substr),
            "expected `{expected_substr}` in `{err}`"
        );
    }

    #[rstest]
    #[case("escape", None, false, false, false, false, Some("<Esc>"))]
    #[case("enter", None, false, false, false, false, Some("<CR>"))]
    #[case("backspace", None, true, false, false, false, Some("<C-BS>"))]
    #[case("delete", None, false, false, false, true, Some("<S-Del>"))]
    #[case("insert", None, false, false, false, false, Some("<Insert>"))]
    #[case("tab", None, false, false, false, true, Some("<S-Tab>"))]
    #[case("space", None, false, false, false, true, Some("<Space>"))]
    #[case("space", None, true, true, false, true, Some("<C-M-Space>"))]
    #[case("up", None, false, false, false, false, Some("<Up>"))]
    #[case("down", None, false, false, false, false, Some("<Down>"))]
    #[case("left", None, false, false, false, false, Some("<Left>"))]
    #[case("right", None, false, false, false, false, Some("<Right>"))]
    #[case("home", None, false, false, false, false, Some("<Home>"))]
    #[case("end", None, false, false, false, false, Some("<End>"))]
    #[case("pageup", None, false, false, false, false, Some("<PageUp>"))]
    #[case("pagedown", None, false, false, false, false, Some("<PageDown>"))]
    #[case("f1", None, false, false, false, false, Some("<F1>"))]
    #[case("f2", None, false, false, false, false, Some("<F2>"))]
    #[case("f3", None, false, false, false, false, Some("<F3>"))]
    #[case("f4", None, false, false, false, false, Some("<F4>"))]
    #[case("f5", None, false, false, false, false, Some("<F5>"))]
    #[case("f6", None, false, false, false, false, Some("<F6>"))]
    #[case("f7", None, false, false, false, false, Some("<F7>"))]
    #[case("f8", None, false, false, false, false, Some("<F8>"))]
    #[case("f9", None, false, false, false, false, Some("<F9>"))]
    #[case("f10", None, false, false, false, false, Some("<F10>"))]
    #[case("f11", None, false, false, false, false, Some("<F11>"))]
    #[case("f12", None, false, false, false, false, Some("<F12>"))]
    #[case("w", None, true, false, false, false, Some("<C-w>"))]
    #[case("a", Some("A"), false, false, false, true, Some("A"))]
    #[case("<", Some("<"), false, false, false, true, Some("<LT>"))]
    #[case("<", None, false, false, false, false, Some("<LT>"))]
    #[case("c", None, false, false, true, false, None)]
    #[case("j", None, false, true, false, true, Some("<M-S-j>"))]
    #[case("6", Some("^"), true, false, false, true, Some("<C-^>"))]
    #[case(",", Some("<"), true, false, false, true, Some("<C-LT>"))]
    #[case("unknown", Some("x"), true, false, false, true, Some("<C-S-x>"))]
    #[case("unknown", None, true, false, false, false, None)]
    #[case("a", None, false, false, false, true, Some("A"))]
    #[case("a", None, false, false, false, false, Some("a"))]
    #[case("ime", Some("日本語"), false, false, false, false, Some("日本語"))]
    #[case("shift", None, false, false, false, true, None)]
    fn translates_common_vim_keystrokes(
        #[case] key: &str,
        #[case] key_char: Option<&str>,
        #[case] control: bool,
        #[case] alt: bool,
        #[case] platform: bool,
        #[case] shift: bool,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            keystroke_to_nvim(key, key_char, control, alt, platform, shift).as_deref(),
            expected
        );
    }

    #[rstest]
    #[case("", "")]
    #[case("plain", "plain")]
    #[case("a<b>c\r\nd\ne", "a<LT>b>c<CR>d<CR>e")]
    #[case("日本語🦀<", "日本語🦀<LT>")]
    fn escapes_nvim_input_text(#[case] raw: &str, #[case] expected: &str) {
        assert_eq!(escape_nvim_input(raw), expected);
    }

    #[rstest]
    // Pure ASCII insertion at start
    #[case::ascii_start("hello", 0, "say hello", Some("say "))]
    // Japanese IME commit + < escaping + newline
    #[case::cjk_escape("abc", 3, "abc日本語<tag>\n", Some("日本語<LT>tag><CR>"))]
    // Backspace 2 chars then insert
    #[case::bs_insert("hello world", 5, "hel!! world", Some("<BS><BS>!!"))]
    // Non-contiguous edit (suffix mutated) falls back to None
    #[case::non_contiguous("hello world", 5, "hello X", None)]
    // No-op edit
    #[case::noop("hello", 2, "hello", Some(""))]
    // Cursor clamped past end
    #[case::cursor_clamped("hi", 99, "hi!", Some("!"))]
    // Non-char-boundary inside 3-byte CJK char -> None
    #[case::cjk_mid_boundary("日本語", 1, "日本語", None)]
    // Non-char-boundary inside 4-byte emoji -> None
    #[case::emoji_mid_boundary("a🦀b", 2, "a🦀b", None)]
    // Backspace over 2-cell wide CJK + 4-byte emoji counts chars, not bytes
    #[case::multibyte_bs("a漢🦀b", "a漢🦀".len(), "a!b", Some("<BS><BS>!"))]
    fn converts_insert_deltas_including_japanese_and_backspaces(
        #[case] base: &str,
        #[case] cursor: usize,
        #[case] current: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            insert_delta_to_nvim_input(base, cursor, current).as_deref(),
            expected
        );
    }
}
