defmodule RefmdWeb.PageControllerTest do
  use RefmdWeb.ConnCase, async: false

  test "GET /", %{conn: conn} do
    conn = get(conn, ~p"/")
    response = html_response(conn, 200)

    assert response =~ ~s(data-rust-ui="gpui")

    assert get_resp_header(conn, "cache-control") == [
             "private, no-cache, no-store, max-age=0, must-revalidate"
           ]

    assert get_resp_header(conn, "cdn-cache-control") == ["no-store"]
  end

  test "share links open the web client", %{conn: conn} do
    conn = get(conn, "/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ")
    page = html_response(conn, 200)
    assert page =~ ~s(data-rust-ui="gpui")

    assert get_resp_header(conn, "cache-control") == [
             "private, no-cache, no-store, max-age=0, must-revalidate"
           ]

    assert get_resp_header(conn, "cdn-cache-control") == ["no-store"]
  end

  test "the web client's pages run only the server's scripts", %{conn: conn} do
    conn = get(conn, ~p"/")
    [policy] = get_resp_header(conn, "content-security-policy")
    assert policy =~ "script-src 'self' 'wasm-unsafe-eval';"
    assert policy =~ "connect-src 'self' https: "
    assert policy =~ "frame-ancestors 'none'"
    refute policy =~ "unsafe-inline';" and policy =~ "script-src 'self' 'unsafe-inline'"

    page = html_response(conn, 200)
    # Every script on the page has a source; none is inline.
    assert Regex.scan(~r/<script(?![^>]*\bsrc=)[^>]*>/, page) == []
    refute page =~ "<style"
  end

  test "the web client can be installed and start offline", %{conn: conn} do
    page = conn |> get(~p"/") |> html_response(200)
    assert page =~ ~s(rel="manifest" href="/manifest.webmanifest")
    # The client registers the service worker itself.
    refute page =~ "client.js"
    assert page =~ ~s(<meta name="csrf-token")

    manifest = build_conn() |> get("/manifest.webmanifest")
    assert manifest.status == 200
    assert %{"start_url" => "/", "display" => "standalone"} = Jason.decode!(manifest.resp_body)

    worker = build_conn() |> get("/sw.js")
    assert worker.status == 200
    assert [type] = get_resp_header(worker, "content-type")
    assert type =~ "javascript"
    assert worker.resp_body =~ ~s(const CACHE = "refmd-client-v3")
    refute worker.resp_body =~ "refmd-client-v2"
    assert worker.resp_body =~ "extractShellAssets"
    assert worker.resp_body =~ ~s(cache: "no-cache")
    assert worker.resp_body =~ ~s[!contentType.includes("text/html")]
    # The worker never answers API requests or sockets from its cache.
    refute worker.resp_body =~ "/api"
  end

  test "sets immutable vs no-cache/cdn-no-store headers across static assets", %{conn: _conn} do
    gen = "0123456789abcdef0123456789abcdef"
    digest = "fedcba9876543210fedcba9876543210"

    tmp_public =
      Path.join(System.tmp_dir!(), "refmd-static-cache-#{System.unique_integer([:positive])}")

    rekindle_root = Path.join(tmp_public, "rekindle")
    File.mkdir_p!(Path.join([rekindle_root, "web", gen]))
    File.write!(Path.join(rekindle_root, "entry.js"), "// Rekindle generation: #{gen}\n")

    File.write!(
      Path.join(rekindle_root, "entry-#{digest}.js"),
      "// Rekindle generation: #{gen}\n"
    )

    File.write!(Path.join([rekindle_root, "web", gen, "app.js"]), "export default () => {};\n")

    previous_rekindle = Application.get_env(:refmd, Rekindle, [])
    Application.put_env(:refmd, Rekindle, Keyword.put(previous_rekindle, :public_dir, tmp_public))

    static_root = Application.app_dir(:refmd, "priv/static")
    plugins_dir = Path.join(static_root, "plugins/web")
    fonts_dir = Path.join(static_root, "fonts/web")
    nvim_dir = Path.join(static_root, "nvim")
    css_digested = Path.join([static_root, "css", "client-#{digest}.css"])
    plugin_file = Path.join(plugins_dir, "#{digest}.wasm")
    font_file = Path.join(fonts_dir, "#{digest}.otf")
    nvim_manifest = Path.join(nvim_dir, "manifest.json")
    nvim_wasm = Path.join(nvim_dir, "nvim-opt.wasm")

    plugins_existed? = File.dir?(plugins_dir)
    fonts_existed? = File.dir?(fonts_dir)
    nvim_existed? = File.dir?(nvim_dir)
    prev_nvim_manifest = File.read(nvim_manifest)
    prev_nvim_wasm = File.read(nvim_wasm)
    File.mkdir_p!(plugins_dir)
    File.mkdir_p!(fonts_dir)
    File.mkdir_p!(nvim_dir)
    File.write!(css_digested, "body{}\n")
    File.write!(plugin_file, <<0, 97, 115, 109, 1, 0, 0, 0>>)
    File.write!(font_file, "OTTO")
    File.write!(nvim_manifest, ~s({"version":"v0.1.2"}\n))
    File.write!(nvim_wasm, <<0, 97, 115, 109, 1, 0, 0, 0>>)

    on_exit(fn ->
      Application.put_env(:refmd, Rekindle, previous_rekindle)
      File.rm_rf!(tmp_public)
      _ = File.rm(css_digested)
      _ = File.rm(plugin_file)
      _ = File.rm(font_file)

      case prev_nvim_manifest do
        {:ok, bytes} -> File.write!(nvim_manifest, bytes)
        _ -> _ = File.rm(nvim_manifest)
      end

      case prev_nvim_wasm do
        {:ok, bytes} -> File.write!(nvim_wasm, bytes)
        _ -> _ = File.rm(nvim_wasm)
      end

      unless plugins_existed?, do: _ = File.rmdir(plugins_dir)
      unless fonts_existed?, do: _ = File.rmdir(fonts_dir)
      unless nvim_existed?, do: _ = File.rmdir(nvim_dir)
    end)

    for mutable_path <- [
          "/sw.js",
          "/manifest.webmanifest",
          "/rekindle/entry.js",
          "/css/client.css",
          "/nvim/manifest.json",
          "/nvim/nvim-opt.wasm",
          "/favicon.ico",
          "/robots.txt"
        ] do
      resp = build_conn() |> get(mutable_path)
      assert resp.status == 200, "expected 200 for #{mutable_path}"

      assert get_resp_header(resp, "cache-control") == [
               "no-cache, max-age=0, must-revalidate"
             ],
             "unexpected cache-control on #{mutable_path}"

      assert get_resp_header(resp, "cdn-cache-control") == ["no-store"],
             "unexpected cdn-cache-control on #{mutable_path}"
    end

    for immutable_path <- [
          "/rekindle/entry-#{digest}.js",
          "/rekindle/web/#{gen}/app.js",
          "/css/client-#{digest}.css",
          "/plugins/web/#{digest}.wasm",
          "/fonts/web/#{digest}.otf"
        ] do
      resp = build_conn() |> get(immutable_path)
      assert resp.status == 200, "expected 200 for #{immutable_path}"

      assert get_resp_header(resp, "cache-control") == [
               "public, max-age=31536000, immutable"
             ],
             "unexpected cache-control on #{immutable_path}"

      assert get_resp_header(resp, "cdn-cache-control") == [],
             "unexpected cdn-cache-control on #{immutable_path}"
    end

    # Missing immutable-pattern paths must never be marked immutable on 404.
    missing = build_conn() |> get("/rekindle/web/#{gen}/missing.js")
    assert missing.status == 404
    refute get_resp_header(missing, "cache-control") == ["public, max-age=31536000, immutable"]
  end

  test "PerfHarness.Bundles.pre_gzip_directory! refreshes entry.js.gz and removes stale .br sidecars" do
    tmp_dir =
      Path.join(System.tmp_dir!(), "refmd-pre-gzip-#{System.unique_integer([:positive])}")

    on_exit(fn -> File.rm_rf!(tmp_dir) end)

    File.mkdir_p!(tmp_dir)
    entry = Path.join(tmp_dir, "entry.js")
    File.write!(entry, "// Rekindle generation: old\n")
    File.write!(entry <> ".gz", :zlib.gzip("// Rekindle generation: old\n"))
    File.write!(entry <> ".br", "stale-brotli")

    # Overwrite entry.js within the same second to simulate a fast rebuild.
    File.write!(entry, "// Rekindle generation: new\n")
    PerfHarness.Bundles.pre_gzip_directory!(tmp_dir)

    assert :zlib.gunzip(File.read!(entry <> ".gz")) == "// Rekindle generation: new\n"
    refute File.exists?(entry <> ".br")
  end

  test "the client's origin is cross-origin isolated, published pages are not", %{conn: conn} do
    page = get(conn, ~p"/")
    assert get_resp_header(page, "cross-origin-embedder-policy") == ["require-corp"]
    assert get_resp_header(page, "cross-origin-opener-policy") == ["same-origin"]

    worker = build_conn() |> get("/sw.js")
    assert get_resp_header(worker, "cross-origin-embedder-policy") == ["require-corp"]
    assert get_resp_header(worker, "cross-origin-resource-policy") == ["same-origin"]

    published = build_conn() |> get("/p/none")
    assert get_resp_header(published, "cross-origin-embedder-policy") == []

    login = build_conn() |> get("/login")
    assert get_resp_header(login, "cross-origin-embedder-policy") == []
  end

  test "REFMD_WEB_CLIENT=false disables web client routes while keeping login and API", %{
    conn: conn
  } do
    previous = Application.get_env(:refmd, :web_client_enabled, true)
    Application.put_env(:refmd, :web_client_enabled, false)

    on_exit(fn -> Application.put_env(:refmd, :web_client_enabled, previous) end)

    assert text_response(get(conn, ~p"/"), 404) =~ "disabled"

    assert text_response(
             get(build_conn(), "/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ"),
             404
           ) =~ "disabled"

    assert html_response(get(build_conn(), ~p"/login"), 200) =~ "Sign in"
    assert json_response(get(build_conn(), ~p"/api/server"), 200)["protocol"] != nil
  end

  test "serves SPA shell on valid routes and 404 on invalid IDs or settings", %{conn: conn} do
    valid_id = Refmd.ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

    assert conn |> get("/") |> html_response(200)
    assert build_conn() |> get("/settings") |> html_response(200)
    assert build_conn() |> get("/settings/account") |> html_response(200)
    assert build_conn() |> get("/settings/INVALID!!") |> response(404)
    assert build_conn() |> get("/#{valid_id}") |> html_response(200)
    assert build_conn() |> get("/#{valid_id}/#{valid_id}") |> html_response(200)
    assert build_conn() |> get("/not-a-valid-id") |> response(404)
    assert build_conn() |> get("/#{valid_id}/bad-doc") |> response(404)
  end

  test "resolves and caches modulepreloads and wasm_preloads from generated entry.js", %{
    conn: conn
  } do
    root = Rekindle.Phoenix.public_root(:refmd)
    gen = String.duplicate("a", 32)
    gen_dir = Path.join([root, "web", gen])
    entry_path = Path.join(root, "entry.js")

    had_entry? = File.exists?(entry_path)
    prev_entry = if had_entry?, do: File.read!(entry_path)

    File.mkdir_p!(gen_dir)
    File.write!(entry_path, "// Rekindle generation: #{gen}\nexport {};\n")
    File.write!(Path.join(gen_dir, "app.js"), "export {};")
    File.write!(Path.join(gen_dir, "main_bg.wasm"), <<0, 97, 115, 109>>)

    on_exit(fn ->
      File.rm_rf!(gen_dir)

      if had_entry? do
        File.write!(entry_path, prev_entry)
      else
        File.rm(entry_path)
      end

      :persistent_term.erase({RefmdWeb.PageController, :web_preload_assets})
    end)

    :persistent_term.erase({RefmdWeb.PageController, :web_preload_assets})

    html1 = conn |> get("/") |> html_response(200)
    assert html1 =~ "web/#{gen}/app.js"
    assert html1 =~ "web/#{gen}/main_bg.wasm"

    html2 = build_conn() |> get("/") |> html_response(200)
    assert html2 =~ "web/#{gen}/app.js"
  end
end
