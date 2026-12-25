defmodule Mix.Tasks.Refmd.OptimizeWeb do
  @shortdoc "Configures Web build flags, optimizes WASM outputs, and writes compressed sidecars"

  @moduledoc """
  Configures size-oriented WebAssembly build flags, post-processes Rekindle
  WebAssembly bundles with `wasm-opt` (including 32 KiB DEFLATE-window function
  similarity clustering), and writes maximal RFC 1952 `.gz` and `.br` (Brotli)
  sidecars for `/rekindle` and `priv/static/plugins/web`:

      mix refmd.optimize_web [--env] [--wasm-opt] [--compress] [--require]

  When none of `--env`, `--wasm-opt`, or `--compress` is given, runs
  `--wasm-opt` and `--compress`.
  """

  use Mix.Task

  import Bitwise

  @compressible_exts ~w(.wasm .js .css .html .json .svg .otf .ttf)
  @digested_pattern ~r/-[0-9a-fA-F]{32}\.[^\/]+$/

  @wasm_feature_flags [
    "--enable-bulk-memory",
    "--enable-nontrapping-float-to-int",
    "--enable-sign-ext",
    "--enable-mutable-globals",
    "--enable-reference-types",
    "--enable-multivalue",
    "--enable-simd"
  ]

  @wasm_strip_flags [
    "--strip-debug",
    "--strip-producers"
  ]

  @sqlite_wasm_flags Enum.join(
                       [
                         "-USQLITE_ENABLE_RTREE",
                         "-USQLITE_ENABLE_SESSION",
                         "-USQLITE_ENABLE_PREUPDATE_HOOK",
                         "-USQLITE_ENABLE_BYTECODE_VTAB",
                         "-USQLITE_ENABLE_DBPAGE_VTAB",
                         "-USQLITE_ENABLE_DBSTAT_VTAB",
                         "-USQLITE_ENABLE_STMTVTAB",
                         "-DSQLITE_OMIT_UTF16",
                         "-DSQLITE_OMIT_TCL_VARIABLE",
                         "-DSQLITE_OMIT_GET_TABLE",
                         "-DSQLITE_OMIT_PROGRESS_CALLBACK"
                       ],
                       " "
                     )

  @impl true
  def run(args) do
    Mix.Task.reenable("refmd.optimize_web")

    {opts, _, _} =
      OptionParser.parse(args,
        strict: [
          env: :boolean,
          wasm_opt: :boolean,
          compress: :boolean,
          require: :boolean,
          dir: :string
        ]
      )

    env_only? = Keyword.get(opts, :env, false)
    wasm_opt? = Keyword.get(opts, :wasm_opt, false)
    compress? = Keyword.get(opts, :compress, false)
    run_post? = not env_only? and not wasm_opt? and not compress?
    require? = Keyword.get(opts, :require, false)

    if env_only? do
      export_build_env!()
    end

    custom_dir = Keyword.get(opts, :dir)
    rekindle_dir = custom_dir || Rekindle.Phoenix.public_root(:refmd)
    plugins_dir = Path.expand("priv/static/plugins/web")

    if run_post? or wasm_opt? do
      optimize_wasm_directory!(rekindle_dir, require: require?)
    end

    if run_post? or compress? do
      compress_directory!(rekindle_dir, force: true)

      if is_nil(custom_dir) do
        compress_directory!(plugins_dir, force: true)
      end
    end

    :ok
  end

  @doc """
  Returns `{env_key, env_val}` pairs that strip host filesystem prefixes from
  `wasm32-unknown-unknown` panic locations, preserve `target_features` until
  post-`wasm-bindgen` `wasm-opt` stripping, and omit unused SQLite extensions
  while preserving FTS5, SQLCipher, math functions, and all engine queries.
  """
  @spec build_env() :: list({String.t(), String.t()})
  def build_env do
    home = System.user_home() || ""
    cargo_home = System.get_env("CARGO_HOME") || Path.join(home, ".cargo")
    rustup_home = System.get_env("RUSTUP_HOME") || Path.join(home, ".rustup")
    cwd = File.cwd!()

    registry_dirs =
      Path.wildcard(Path.join(cargo_home, "registry/src/*")) ++
        [Path.join(cargo_home, "registry/src")]

    toolchain_dirs =
      Path.wildcard(Path.join(rustup_home, "toolchains/*/lib/rustlib/src/rust/library")) ++
        [Path.join(rustup_home, "toolchains")]

    remaps =
      (registry_dirs ++ toolchain_dirs ++ [cwd])
      |> Enum.map(&"--remap-path-prefix=#{&1}=_")
      |> Enum.join(" ")

    target_flags =
      "-Cstrip=debuginfo -Ctarget-feature=+bulk-memory,+mutable-globals,+nontrapping-fptoint,+sign-ext,+reference-types,+multivalue"

    extra_flags = remaps <> " " <> target_flags
    existing_rustflags = System.get_env("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS") || ""

    rustflags =
      cond do
        existing_rustflags == "" ->
          extra_flags

        String.contains?(existing_rustflags, target_flags) ->
          existing_rustflags

        true ->
          existing_rustflags <> " " <> extra_flags
      end

    sqlite_flags = System.get_env("SQLITE_WASM_RS_FLAGS") || @sqlite_wasm_flags

    [
      {"CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS", rustflags},
      {"SQLITE_WASM_RS_FLAGS", sqlite_flags}
    ]
  end

  @doc """
  Exports `build_env/0` into the current OS process environment for subsequent
  Mix tasks (such as `mix rekindle.build web --release` during `assets.deploy`).
  """
  @spec export_build_env!() :: :ok
  def export_build_env! do
    for {k, v} <- build_env() do
      System.put_env(k, v)
    end

    :ok
  end

  @doc """
  Locates a `wasm-opt` binary from `WASM_OPT`, `PATH`, or standard `wasm-pack` /
  `rekindle` toolchain caches.
  """
  @spec find_wasm_opt() :: String.t() | nil
  def find_wasm_opt do
    env_bin =
      case System.get_env("WASM_OPT") do
        s when is_binary(s) and s != "" -> if File.regular?(s), do: s, else: nil
        _ -> nil
      end

    env_bin || System.find_executable("wasm-opt") || find_cached_wasm_opt()
  end

  defp find_cached_wasm_opt do
    home = System.user_home()

    if is_binary(home) do
      [
        Path.join(home, ".cache/.wasm-pack/wasm-opt-*/bin/wasm-opt"),
        Path.join(home, ".cache/rekindle/**/wasm-opt"),
        Path.join(home, ".local/share/**/wasm-opt")
      ]
      |> Enum.flat_map(&Path.wildcard/1)
      |> Enum.filter(&File.regular?/1)
      |> Enum.sort(:desc)
      |> List.first()
    else
      nil
    end
  end

  @doc """
  Locates a working `7zz` / `7z` executable for maximal RFC 1952 DEFLATE `.gz`
  compression, verifying it executes cleanly (skipping unconfigured shims).
  """
  @spec find_7z() :: String.t() | nil
  def find_7z do
    home = System.user_home()

    cached =
      if is_binary(home) do
        Path.wildcard(Path.join(home, ".local/share/mise/installs/7zip/*/7zz"))
        |> Enum.sort(:desc)
      else
        []
      end

    candidates =
      [System.get_env("SEVEN_ZIP")] ++
        cached ++
        [System.find_executable("7zz"), System.find_executable("7z")]

    candidates
    |> Enum.reject(&is_nil/1)
    |> Enum.uniq()
    |> Enum.find(fn bin ->
      File.regular?(bin) and
        match?({_, 0}, System.cmd(bin, ["i"], stderr_to_stdout: true))
    end)
  rescue
    _ -> nil
  end

  @doc """
  Runs `wasm-opt` + 32 KiB DEFLATE-window function similarity clustering across
  all non-digested `.wasm` modules under `dir`, replacing each file atomically
  with whichever candidate yields the smallest gzipped size.
  """
  @spec optimize_wasm_directory!(String.t(), keyword()) :: :ok
  def optimize_wasm_directory!(dir, opts \\ []) do
    if File.dir?(dir) do
      require? = Keyword.get(opts, :require, false)

      case find_wasm_opt() do
        nil ->
          if require? do
            Mix.raise("wasm-opt executable not found (set WASM_OPT or install binaryen)")
          else
            Mix.shell().info("wasm-opt not found; skipping post-link WASM pass")
            :ok
          end

        wasm_opt ->
          wasms =
            Path.wildcard(Path.join(dir, "**/*.wasm"))
            |> Enum.filter(&File.regular?/1)
            |> Enum.reject(fn p ->
              String.contains?(p, "/.tmp-") or Regex.match?(@digested_pattern, p)
            end)

          wasms
          |> Task.async_stream(
            &optimize_single_wasm!(wasm_opt, &1, require?),
            max_concurrency: max(div(System.schedulers_online(), 4), 2),
            ordered: false,
            timeout: :infinity
          )
          |> Stream.run()

          :ok
      end
    else
      :ok
    end
  end

  defp optimize_single_wasm!(wasm_opt, path, require?) do
    uid = System.unique_integer([:positive])
    step1_path = "#{path}.opt1-#{uid}.tmp"
    named_path = "#{path}.named-#{uid}.tmp"
    step2_path = "#{path}.opt2-#{uid}.tmp"

    try do
      orig = File.read!(path)
      orig_gz_size = byte_size(gzip_zlib_best(orig))

      step1_flags =
        ["-O1"] ++ @wasm_feature_flags ++ @wasm_strip_flags ++ [path, "-o", step1_path]

      case System.cmd(wasm_opt, step1_flags, stderr_to_stdout: true) do
        {_, 0} ->
          step1 = File.read!(step1_path)
          step1_gz_size = byte_size(gzip_zlib_best(step1))

          {best_bytes, best_gz_size} =
            if step1_gz_size < orig_gz_size,
              do: {step1, step1_gz_size},
              else: {orig, orig_gz_size}

          # Cluster functions with identical signature and bytecode prefix within
          # DEFLATE's 32 KiB sliding window via a temporary WASM `name` section
          # that `wasm-opt --reorder-functions-by-name --strip-debug` consumes
          # and immediately strips.
          best_bytes =
            case cluster_wasm_functions(wasm_opt, best_bytes, named_path, step2_path) do
              {:ok, clustered} ->
                if byte_size(gzip_zlib_best(clustered)) < best_gz_size,
                  do: clustered,
                  else: best_bytes

              :error ->
                best_bytes
            end

          if best_bytes != orig do
            File.write!(step1_path, best_bytes)
            File.rename!(step1_path, path)
          end

        {out, status} ->
          if require? do
            Mix.raise("wasm-opt exited with #{status} on #{path}:\n#{out}")
          end
      end
    after
      File.rm(step1_path)
      File.rm(named_path)
      File.rm(step2_path)
    end
  end

  defp cluster_wasm_functions(wasm_opt, wasm_bytes, named_path, out_path) do
    with {:ok, named_wasm} <- inject_similarity_names(wasm_bytes) do
      File.write!(named_path, named_wasm)

      reorder_flags =
        ["--reorder-functions-by-name"] ++
          @wasm_feature_flags ++ @wasm_strip_flags ++ [named_path, "-o", out_path]

      case System.cmd(wasm_opt, reorder_flags, stderr_to_stdout: true) do
        {_, 0} -> {:ok, File.read!(out_path)}
        _ -> :error
      end
    end
  rescue
    _ -> :error
  end

  # Parses WebAssembly Import (2), Function (3), and Code (10) sections to build
  # a temporary Appendix A.3 `name` custom section keyed by `(type_idx, prefix48)`
  # so `wasm-opt --reorder-functions-by-name` places monomorphized siblings
  # adjacent within DEFLATE's 32 KiB window.
  defp inject_similarity_names(<<0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, rest::binary>>) do
    {kept_iodata, n_imp, types, bodies} = parse_wasm_sections(rest, [], 0, [], [])

    if length(types) == length(bodies) and types != [] do
      count_leb = encode_uleb128(length(bodies))

      entries_iodata =
        types
        |> Enum.zip(bodies)
        |> Enum.with_index()
        |> Enum.map(fn {{type_idx, body}, idx} ->
          prefix = if byte_size(body) > 48, do: binary_part(body, 0, 48), else: body

          name =
            (Integer.to_string(type_idx, 16) |> String.pad_leading(4, "0")) <>
              "_" <>
              Base.encode16(prefix, case: :lower) <>
              "_" <>
              (Integer.to_string(idx, 16) |> String.pad_leading(5, "0"))

          [encode_uleb128(n_imp + idx), encode_uleb128(byte_size(name)), name]
        end)

      namemap = IO.iodata_to_binary([count_leb | entries_iodata])
      sub1 = [0x01, encode_uleb128(byte_size(namemap)), namemap]
      payload = IO.iodata_to_binary([0x04, "name" | sub1])
      custom_sec = [0x00, encode_uleb128(byte_size(payload)), payload]

      {:ok,
       IO.iodata_to_binary([
         <<0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00>>,
         kept_iodata,
         custom_sec
       ])}
    else
      :error
    end
  end

  defp inject_similarity_names(_), do: :error

  defp parse_wasm_sections(<<>>, kept, n_imp, types, bodies) do
    {Enum.reverse(kept), n_imp, types, bodies}
  end

  defp parse_wasm_sections(<<sid, rest::binary>>, kept, n_imp, types, bodies) do
    {sz, after_sz} = decode_uleb128(rest)
    <<sec::binary-size(^sz), tail::binary>> = after_sz
    raw_sec = [sid, encode_uleb128(sz), sec]

    case sid do
      0 ->
        {name_len, after_name_len} = decode_uleb128(sec)
        <<cname::binary-size(^name_len), _::binary>> = after_name_len

        if cname == "name" do
          parse_wasm_sections(tail, kept, n_imp, types, bodies)
        else
          parse_wasm_sections(tail, [raw_sec | kept], n_imp, types, bodies)
        end

      2 ->
        {cnt, p} = decode_uleb128(sec)
        imp_funcs = count_imported_funcs(cnt, p, 0)
        parse_wasm_sections(tail, [raw_sec | kept], n_imp + imp_funcs, types, bodies)

      3 ->
        {cnt, p} = decode_uleb128(sec)
        parsed_types = decode_type_indices(cnt, p, [])
        parse_wasm_sections(tail, [raw_sec | kept], n_imp, parsed_types, bodies)

      10 ->
        {cnt, p} = decode_uleb128(sec)
        parsed_bodies = decode_code_bodies(cnt, p, [])
        parse_wasm_sections(tail, [raw_sec | kept], n_imp, types, parsed_bodies)

      _ ->
        parse_wasm_sections(tail, [raw_sec | kept], n_imp, types, bodies)
    end
  end

  defp count_imported_funcs(0, _bin, acc), do: acc

  defp count_imported_funcs(n, bin, acc) do
    {ml, p1} = decode_uleb128(bin)
    <<_mod::binary-size(^ml), p2::binary>> = p1
    {nl, p3} = decode_uleb128(p2)
    <<_nm::binary-size(^nl), kind, p4::binary>> = p3

    case kind do
      0 ->
        {_type_idx, p5} = decode_uleb128(p4)
        count_imported_funcs(n - 1, p5, acc + 1)

      1 ->
        <<_reftype, p5::binary>> = p4
        p6 = skip_limits(p5)
        count_imported_funcs(n - 1, p6, acc)

      2 ->
        p5 = skip_limits(p4)
        count_imported_funcs(n - 1, p5, acc)

      3 ->
        <<_valtype, _mut, p5::binary>> = p4
        count_imported_funcs(n - 1, p5, acc)
    end
  end

  defp skip_limits(bin) do
    {flags, p1} = decode_uleb128(bin)
    {_initial, p2} = decode_uleb128(p1)

    if (flags &&& 1) == 1 do
      {_max, p3} = decode_uleb128(p2)
      p3
    else
      p2
    end
  end

  defp decode_type_indices(0, _bin, acc), do: Enum.reverse(acc)

  defp decode_type_indices(n, bin, acc) do
    {t, rest} = decode_uleb128(bin)
    decode_type_indices(n - 1, rest, [t | acc])
  end

  defp decode_code_bodies(0, _bin, acc), do: Enum.reverse(acc)

  defp decode_code_bodies(n, bin, acc) do
    {bsz, p1} = decode_uleb128(bin)
    <<body::binary-size(^bsz), rest::binary>> = p1
    decode_code_bodies(n - 1, rest, [body | acc])
  end

  defp decode_uleb128(binary, shift \\ 0, acc \\ 0)

  defp decode_uleb128(<<1::1, bits::7, rest::binary>>, shift, acc),
    do: decode_uleb128(rest, shift + 7, acc ||| bits <<< shift)

  defp decode_uleb128(<<0::1, bits::7, rest::binary>>, shift, acc),
    do: {acc ||| bits <<< shift, rest}

  defp encode_uleb128(v) when v < 128, do: <<v>>

  defp encode_uleb128(v),
    do: <<1::1, v &&& 0x7F::7, encode_uleb128(v >>> 7)::binary>>

  @doc """
  Compresses `binary` with standard RFC 1952 gzip at level 9 using OTP `:zlib`
  (or `7zz` optimal DEFLATE for binaries >= 16 KiB when available).
  """
  @spec gzip_best(binary()) :: binary()
  def gzip_best(binary) when is_binary(binary) do
    if byte_size(binary) >= 16_384 do
      case find_7z() do
        bin when is_binary(bin) ->
          tmp_dir =
            Path.join(
              System.tmp_dir!(),
              "refmd-gz-#{System.unique_integer([:positive])}"
            )

          File.mkdir_p!(tmp_dir)

          try do
            in_path = Path.join(tmp_dir, "asset.bin")
            out_path = Path.join(tmp_dir, "asset.bin.gz")
            File.write!(in_path, binary)

            case gzip_file_7z(bin, in_path, out_path) do
              :ok -> File.read!(out_path)
              :error -> gzip_zlib_best(binary)
            end
          after
            File.rm_rf(tmp_dir)
          end

        nil ->
          gzip_zlib_best(binary)
      end
    else
      gzip_zlib_best(binary)
    end
  end

  @doc false
  @spec gzip_zlib_best(binary()) :: binary()
  def gzip_zlib_best(binary) when is_binary(binary) do
    z = :zlib.open()

    try do
      :ok = :zlib.deflateInit(z, 9, :deflated, 31, 9, :default)
      data = :zlib.deflate(z, binary, :finish)
      :zlib.deflateEnd(z)
      IO.iodata_to_binary(data)
    after
      :zlib.close(z)
    end
  end

  @doc """
  Writes `.gz` (optimal RFC 1952 DEFLATE) and `.br` (Brotli quality 6, when
  `brotli` is on `PATH`) sidecars alongside compressible static files under `dir`.

  Options:
    * `:force` - when `true`, recompresses `.gz` and `.br` sidecars even when
      their modification timestamp is newer than the source file (used after
      `mix phx.digest` overwrites `.gz` sidecars with level-6 `:zlib.gzip`).
  """
  @spec compress_directory!(String.t(), keyword()) :: :ok
  def compress_directory!(dir, opts \\ []) do
    if File.dir?(dir) do
      force? = Keyword.get(opts, :force, false)
      brotli = System.find_executable("brotli")
      seven_z = find_7z()

      files =
        Path.wildcard(Path.join(dir, "**/*"))
        |> Enum.filter(&File.regular?/1)
        |> Enum.reject(fn p ->
          String.contains?(p, "/.tmp-") or
            String.ends_with?(p, ".gz") or
            String.ends_with?(p, ".br") or
            String.ends_with?(p, ".d.ts") or
            String.ends_with?(p, ".map")
        end)
        |> Enum.filter(fn p ->
          Enum.any?(@compressible_exts, &String.ends_with?(p, &1))
        end)

      files
      |> Task.async_stream(
        &compress_file!(&1, brotli, seven_z, force?),
        max_concurrency: max(div(System.schedulers_online(), 2), 2),
        ordered: false,
        timeout: :infinity
      )
      |> Stream.run()
    end

    :ok
  end

  @doc false
  @spec compress_file!(String.t(), String.t() | nil, String.t() | nil, boolean()) :: :ok
  def compress_file!(
        path,
        brotli \\ System.find_executable("brotli"),
        seven_z \\ find_7z(),
        force? \\ false
      ) do
    stat = File.stat!(path, time: :posix)
    src_mtime = stat.mtime
    gz_path = path <> ".gz"

    case File.stat(gz_path, time: :posix) do
      {:ok, %{mtime: gz_mtime, size: existing_gz_size}} when existing_gz_size > 0 ->
        cond do
          gz_mtime < src_mtime ->
            write_gzip_sidecar!(path, gz_path, stat.size, seven_z, :always)

          force? or gz_mtime == src_mtime ->
            write_gzip_sidecar!(
              path,
              gz_path,
              stat.size,
              seven_z,
              {:if_smaller_or_changed, existing_gz_size}
            )

          true ->
            :ok
        end

      _ ->
        write_gzip_sidecar!(path, gz_path, stat.size, seven_z, :always)
    end

    if is_binary(brotli) do
      br_path = path <> ".br"

      if force? or stale_or_same_second_sidecar?(br_path, src_mtime) do
        write_brotli_sidecar(path, brotli)
      end
    end

    :ok
  end

  defp write_gzip_sidecar!(path, gz_path, size, seven_z, replace_mode)
       when is_binary(seven_z) and size >= 16_384 do
    tmp_gz = "#{gz_path}.#{System.unique_integer([:positive])}.tmp.gz"

    try do
      case gzip_file_7z(seven_z, path, tmp_gz) do
        :ok ->
          maybe_replace_gzip_file!(tmp_gz, gz_path, replace_mode)

        :error ->
          write_zlib_gzip_sidecar!(path, gz_path, replace_mode)
      end
    after
      File.rm(tmp_gz)
    end
  end

  defp write_gzip_sidecar!(path, gz_path, _size, _seven_z, replace_mode) do
    write_zlib_gzip_sidecar!(path, gz_path, replace_mode)
  end

  defp write_zlib_gzip_sidecar!(path, gz_path, replace_mode) do
    new_gz = gzip_zlib_best(File.read!(path))

    if should_replace_gzip_bytes?(new_gz, gz_path, replace_mode) do
      tmp_gz = "#{gz_path}.#{System.unique_integer([:positive])}.tmp.gz"

      try do
        File.write!(tmp_gz, new_gz)
        File.rename!(tmp_gz, gz_path)
      after
        File.rm(tmp_gz)
      end
    end
  end

  defp maybe_replace_gzip_file!(tmp_gz, gz_path, :always) do
    File.rename!(tmp_gz, gz_path)
  end

  defp maybe_replace_gzip_file!(
         tmp_gz,
         gz_path,
         {:if_smaller_or_changed, existing_size}
       ) do
    new_size = File.stat!(tmp_gz).size

    replace? =
      with {:ok, existing_trailer} <- read_gzip_trailer(gz_path, existing_size),
           {:ok, new_trailer} <- read_gzip_trailer(tmp_gz, new_size),
           true <- existing_trailer == new_trailer do
        new_size < existing_size
      else
        _ -> true
      end

    if replace? do
      File.rename!(tmp_gz, gz_path)
    end
  end

  defp should_replace_gzip_bytes?(_new_gz, _gz_path, :always), do: true

  defp should_replace_gzip_bytes?(
         new_gz,
         gz_path,
         {:if_smaller_or_changed, existing_size}
       ) do
    new_size = byte_size(new_gz)

    with true <- new_size >= 18,
         {:ok, existing_trailer} <- read_gzip_trailer(gz_path, existing_size),
         new_trailer = binary_part(new_gz, new_size - 8, 8),
         true <- existing_trailer == new_trailer do
      new_size < existing_size
    else
      _ -> true
    end
  end

  defp read_gzip_trailer(path, size) when size >= 18 do
    case :file.open(path, [:read, :raw, :binary]) do
      {:ok, fd} ->
        try do
          case :file.pread(fd, size - 8, 8) do
            {:ok, <<_::binary-size(8)>> = trailer} -> {:ok, trailer}
            _ -> :error
          end
        after
          :file.close(fd)
        end

      _ ->
        :error
    end
  end

  defp read_gzip_trailer(_path, _size), do: :error

  defp gzip_file_7z(seven_z, src_path, dst_gz_path) do
    File.rm(dst_gz_path)

    case System.cmd(
           seven_z,
           ["a", "-tgzip", "-mx=9", "-mfb=258", "-mpass=15", dst_gz_path, src_path],
           stderr_to_stdout: true
         ) do
      {_, 0} ->
        case File.read(dst_gz_path) do
          {:ok, <<0x1F, 0x8B, _::binary>>} -> :ok
          _ -> :error
        end

      _ ->
        :error
    end
  end

  @doc false
  @spec write_brotli_sidecar(String.t(), String.t() | nil) :: {:ok, String.t()} | :skipped
  def write_brotli_sidecar(path, brotli \\ System.find_executable("brotli")) do
    if is_binary(brotli) do
      br_path = path <> ".br"
      tmp_br = "#{br_path}.#{System.unique_integer([:positive])}.tmp.br"

      try do
        case System.cmd(brotli, ["-f", "-k", "-q", "6", "-o", tmp_br, path],
               stderr_to_stdout: true
             ) do
          {_, 0} ->
            File.rename!(tmp_br, br_path)
            {:ok, br_path}

          _ ->
            :skipped
        end
      after
        File.rm(tmp_br)
      end
    else
      :skipped
    end
  end

  defp stale_or_same_second_sidecar?(sidecar_path, src_mtime) do
    case File.stat(sidecar_path, time: :posix) do
      {:ok, %{mtime: mtime, size: size}} when size > 0 -> mtime <= src_mtime
      _ -> true
    end
  end
end
