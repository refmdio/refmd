defmodule RefmdWeb.RouterSwExtensionTest do
  use ExUnit.Case, async: true

  defp route_pipelines(route) do
    sample_path =
      route.path
      |> String.replace(~r/:[a-zA-Z0-9_]+/, "AAAAAAAAAAAAAAAAAAAAAA")
      |> String.replace(~r/\*[a-zA-Z0-9_]+/, "sample")

    verb = route.verb |> to_string() |> String.upcase()

    case Phoenix.Router.route_info(RefmdWeb.Router, verb, sample_path, "localhost") do
      %{pipe_through: pipes} -> pipes
      _ -> []
    end
  end

  describe "RefmdWeb.Router surface invariants" do
    test "every route belongs to an explicit expected pipeline and no unguarded /api route exists" do
      routes = RefmdWeb.Router.__routes__()
      assert length(routes) > 40

      allowed_pipe_throughs =
        MapSet.new([
          [:browser, :client],
          [:browser, :page],
          [:deep_link, :browser, :client],
          [:api],
          [:api_binary],
          [:public_api],
          [:api_session],
          [:dbsc],
          [:s2s_api],
          [:attesto_phoenix_config],
          [:browser],
          []
        ])

      for route <- routes do
        pipes = route_pipelines(route)

        assert MapSet.member?(allowed_pipe_throughs, pipes),
               "unexpected pipeline #{inspect(pipes)} on #{route.verb} #{route.path}"

        # Every /api route must be explicitly in :api, :api_binary, :api_session, :dbsc,
        # :public_api (guest/server), or the single WebSocket upgrade /api/git-relay/connect.
        if String.starts_with?(route.path, "/api") do
          assert pipes in [[:api], [:api_binary], [:api_session], [:dbsc], [:public_api]] or
                   route.path == "/api/git-relay/connect",
                 "unguarded /api route: #{route.verb} #{route.path} (#{inspect(pipes)})"
        end

        # Every /_refmd/federation/v1 route must go through :s2s_api (ML-DSA-87 S2sAuth).
        if String.starts_with?(route.path, "/_refmd/federation/v1") do
          assert pipes == [:s2s_api],
                 "S2S route missing :s2s_api pipeline: #{route.verb} #{route.path}"
        end
      end
    end
  end

  describe "priv/static/sw.js server-bypass synchronization with Router and Endpoint" do
    test "appNavigation regex excludes every non-SPA server route prefix and both WebSocket paths" do
      sw = File.read!("priv/static/sw.js")

      [_, pattern] =
        Regex.run(
          ~r/const appNavigation = \(request, url\) =>\s+request\.mode === "navigate" &&\s+!\/([^\/]+(?:\\\/[^\/]+)*)\/\.test\(/s,
          sw
        )

      exclude_regex = Regex.compile!(pattern)

      # Derive all non-SPA top-level prefixes directly from RefmdWeb.Router.__routes__()
      spa_pipelines = [[:browser, :client], [:deep_link, :browser, :client]]

      server_prefixes =
        RefmdWeb.Router.__routes__()
        |> Enum.reject(&(route_pipelines(&1) in spa_pipelines))
        |> Enum.map(fn %{path: path} ->
          path
          |> String.trim_leading("/")
          |> String.split("/", parts: 2)
          |> hd()
        end)
        |> Enum.reject(&(&1 == "" or String.starts_with?(&1, ":")))
        |> Enum.uniq()

      # Also include Endpoint sockets and operational endpoints
      all_server_paths =
        Enum.map(server_prefixes, &("/" <> &1)) ++
          [
            "/socket",
            "/socket/websocket",
            "/guest_socket",
            "/guest_socket/websocket",
            "/healthz",
            "/readyz"
          ]

      for path <- all_server_paths do
        assert Regex.match?(exclude_regex, path),
               "priv/static/sw.js appNavigation regex does NOT exclude server path #{path}"
      end

      # SPA routes must NOT be excluded by appNavigation
      for spa_path <- [
            "/",
            "/settings",
            "/settings/account",
            "/s/AAAAAAAAAAAAAAAAAAAAAA/BBBBBBBBBBBBBBBBBBBBBB",
            "/AAAAAAAAAAAAAAAAAAAAAA",
            "/AAAAAAAAAAAAAAAAAAAAAA/BBBBBBBBBBBBBBBBBBBBBB"
          ] do
        refute Regex.match?(exclude_regex, spa_path),
               "priv/static/sw.js appNavigation regex unexpectedly excluded SPA path #{spa_path}"
      end
    end
  end

  describe "extension/ MV3 static & packaging verification (pure Elixir, no Node)" do
    test "extension/manifest.json conforms to MV3 invariants and all referenced assets exist" do
      manifest = "extension/manifest.json" |> File.read!() |> JSON.decode!()

      assert manifest["manifest_version"] == 3
      assert is_binary(manifest["name"]) and manifest["name"] != ""
      assert Regex.match?(~r/^\d+(\.\d+){0,3}$/, manifest["version"])
      assert manifest["background"] == %{"service_worker" => "background.js", "type" => "module"}
      assert Enum.sort(manifest["permissions"]) == ["activeTab", "scripting", "storage"]
      assert manifest["host_permissions"] == ["https://*/*"]

      # Verify every referenced icon, popup, background, and content script exists and is non-empty
      referenced_files =
        Map.values(manifest["icons"]) ++
          Map.values(manifest["action"]["default_icon"]) ++
          [manifest["action"]["default_popup"], manifest["background"]["service_worker"]] ++
          Enum.flat_map(manifest["content_scripts"], & &1["js"])

      for rel <- Enum.uniq(referenced_files) do
        path = Path.join("extension", rel)
        assert File.regular?(path), "missing extension asset: #{path}"
        assert File.stat!(path).size > 0, "empty extension asset: #{path}"
      end

      # Basic static hygiene: no eval() or new Function() in extension scripts
      for js <- ["background.js", "content.js", "origins.js", "popup.js"] do
        source = File.read!(Path.join("extension", js))
        refute source =~ ~r/\beval\s*\(/, "forbidden eval() in extension/#{js}"
        refute source =~ ~r/\bnew\s+Function\s*\(/, "forbidden new Function() in extension/#{js}"
      end
    end

    test "Mix.Tasks.Refmd.Extension.package!/2 builds valid Chromium and Firefox MV3 ZIP archives" do
      tmp_dir =
        Path.join(System.tmp_dir!(), "refmd_ext_test_#{System.unique_integer([:positive])}")

      on_exit(fn -> File.rm_rf!(tmp_dir) end)

      [chromium_zip, firefox_zip] = Mix.Tasks.Refmd.Extension.package!(tmp_dir, "v1.2.3-rc1")
      assert String.ends_with?(chromium_zip, "refmd-extension-chromium-1.2.3-rc1.zip")
      assert String.ends_with?(firefox_zip, "refmd-extension-firefox-1.2.3-rc1.zip")

      {:ok, cr_files} = :zip.unzip(String.to_charlist(chromium_zip), [:memory])
      {:ok, ff_files} = :zip.unzip(String.to_charlist(firefox_zip), [:memory])

      cr_map = Map.new(cr_files, fn {name, bin} -> {to_string(name), bin} end)
      ff_map = Map.new(ff_files, fn {name, bin} -> {to_string(name), bin} end)

      assert Map.keys(cr_map) |> Enum.sort() == Map.keys(ff_map) |> Enum.sort()
      assert Map.has_key?(cr_map, "manifest.json")
      assert Map.has_key?(cr_map, "background.js")

      cr_manifest = JSON.decode!(cr_map["manifest.json"])
      ff_manifest = JSON.decode!(ff_map["manifest.json"])

      assert cr_manifest["version"] == "1.2.3"
      assert ff_manifest["version"] == "1.2.3"
      assert cr_manifest["background"]["service_worker"] == "background.js"
      assert ff_manifest["background"]["scripts"] == ["background.js"]
      assert ff_manifest["browser_specific_settings"]["gecko"]["id"] == "companion@refmd.io"

      # Fallback version when label has all-zero components (e.g. v0.0.0-abc123)
      [cr_zero, _ff_zero] = Mix.Tasks.Refmd.Extension.package!(tmp_dir, "v0.0.0-deadbeef")
      {:ok, zero_files} = :zip.unzip(String.to_charlist(cr_zero), [:memory])

      zero_manifest =
        zero_files
        |> Enum.into(%{}, fn {k, v} -> {to_string(k), v} end)
        |> Map.fetch!("manifest.json")
        |> JSON.decode!()

      assert zero_manifest["version"] == "0.1.0"
    end
  end
end
