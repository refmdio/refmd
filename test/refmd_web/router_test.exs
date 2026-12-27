defmodule RefmdWeb.RouterTest do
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
end
