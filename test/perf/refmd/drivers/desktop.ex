defmodule Refmd.Perf.Drivers.Desktop do
  @moduledoc false
  # Layer 3 (`L3_e2e`) native Desktop driver implementing `Refmd.Perf.Drivers.Client`.
  #
  # Drives the isolated `target/perf-harness/release/desktop` binary (built with
  # `--features perf-harness-desktop`) against the REAL ephemeral Phoenix +
  # PostgreSQL server via standard OAuth 2.0 + PKCE + DPoP (`SignIn::begin` on
  # first boot, `session::resume` on `cold_boot` restarts), with isolated
  # `XDG_CACHE_HOME` and `REFMD_PLUGIN_DIR`.

  @behaviour Refmd.Perf.Drivers.Client

  defstruct [
    :bin_path,
    :data_dir,
    :plugin_dir,
    :base_url,
    :email,
    :password,
    :port_agent,
    :next_id,
    :boot_ms
  ]

  @impl true
  def platform, do: "desktop"

  @impl true
  def start(opts) do
    bin_path = Keyword.fetch!(opts, :desktop_bin)
    data_dir = Keyword.fetch!(opts, :data_dir)
    plugin_dir = Keyword.fetch!(opts, :plugin_dir)
    base_url = Keyword.fetch!(opts, :base_url)
    email = Keyword.fetch!(opts, :email)
    password = Keyword.fetch!(opts, :password)

    File.mkdir_p!(data_dir)
    File.mkdir_p!(Path.join(data_dir, "xdg-cache"))

    {:ok, port_agent} = Agent.start_link(fn -> nil end)

    try do
      {port, ready} =
        spawn_desktop!(bin_path, data_dir, plugin_dir, base_url, %{
          email: email,
          password: password
        })

      Agent.update(port_agent, fn _ -> port end)

      unless ready["live_server"] == true do
        raise "Desktop perf-harness did not connect to live Phoenix server: #{inspect(ready)}"
      end

      state = %__MODULE__{
        bin_path: bin_path,
        data_dir: data_dir,
        plugin_dir: plugin_dir,
        base_url: base_url,
        email: email,
        password: password,
        port_agent: port_agent,
        next_id: 1,
        boot_ms: ready["boot_ms"]
      }

      {:ok, state,
       %{
         "initial_boot_ms" => ready["boot_ms"],
         "live_server" => ready["live_server"],
         "db_objects" => ready["db_objects"]
       }}
    rescue
      e ->
        stop_agent_port(port_agent)
        reraise e, __STACKTRACE__
    end
  end

  @impl true
  def seed_workspace(state, spec) do
    {resp, state} =
      rpc!(state, "seed_workspace", %{
        "doc_count" => spec.doc_count,
        "secondary_doc_count" => spec.secondary_doc_count,
        "tertiary_doc_count" => spec.tertiary_doc_count,
        "trashed_count" => spec.trashed_count,
        "history_revisions" => spec.history_revisions,
        "large_title" => spec.large_title,
        "large_body" => spec.large_body,
        "small_body" => spec.small_body
      })

    {:ok, state, resp}
  end

  @impl true
  def expand_tree(state, min_expanded_rows) do
    {resp, state} = rpc!(state, "expand_tree", %{"min_expanded_rows" => min_expanded_rows})
    {:ok, state, resp}
  end

  @impl true
  def verify_state(state, contract_opts) do
    {resp, state} = rpc!(state, "verify_state", contract_opts)
    {db_stats, state} = rpc!(state, "db_stats", %{})
    {:ok, state, Map.merge(resp, db_stats)}
  end

  @impl true
  def measure_cold_boot(state, doc_ref, iterations) do
    stop_current_port(state)

    results =
      for _ <- 1..iterations do
        stop_current_port(state)
        t0 = System.monotonic_time(:nanosecond)

        {port, ready} =
          spawn_desktop!(state.bin_path, state.data_dir, state.plugin_dir, state.base_url, nil)

        Agent.update(state.port_agent, fn _ -> port end)
        wall_ms = (System.monotonic_time(:nanosecond) - t0) / 1_000_000.0

        {status, _} = rpc!(state, "status", %{})

        unless ready["live_server"] == true and
                 status["online"] == true and
                 (status["doc_count"] || 0) >= doc_ref["doc_count"] and
                 (status["rendered_bytes"] || 0) >= doc_ref["large_bytes"] and
                 (status["in_flight_rpcs"] || 0) == 0 do
          raise "Desktop cold_boot failed State/Settle check: ready=#{inspect(ready)} status=#{inspect(status)}"
        end

        {wall_ms, ready["db_objects"] || 0}
      end

    samples = Enum.map(results, &elem(&1, 0))
    db_objects = results |> List.last() |> elem(1)

    {:ok, %{state | next_id: state.next_id + iterations + 1}, samples,
     %{
       db_persisted: true,
       live_server: true,
       docs: doc_ref["doc_count"],
       db_objects: db_objects,
       in_flight_rpcs: 0
     }}
  end

  @impl true
  def measure_open_cached(state, doc_ref, iterations) do
    {resp, state} =
      rpc!(state, "open_cached", %{
        "resource" => doc_ref["large_doc"],
        "other_resource" => doc_ref["other_doc"],
        "min_bytes" => doc_ref["large_bytes"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{}}
  end

  @impl true
  def measure_typing(state, iterations) do
    {resp, state} = rpc!(state, "measure_typing", %{"iterations" => iterations})

    {:ok, state, resp["samples_ms"],
     %{
       save_p50_ms: resp["save_p50_ms"],
       save_p95_ms: resp["save_p95_ms"],
       mutate_p50_ms: resp["mutate_p50_ms"],
       draw_p50_ms: resp["draw_p50_ms"],
       draw_p95_ms: resp["draw_p95_ms"],
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"]
     }}
  end

  @impl true
  def measure_burst_typing(state, iterations) do
    {resp, state} = rpc!(state, "measure_burst_typing", %{"keys" => iterations})

    {:ok, state, resp["samples_ms"],
     %{
       burst_keys: resp["burst_keys"],
       dropped_frames_16ms: resp["dropped_frames_16ms"],
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"]
     }}
  end

  @impl true
  def measure_scroll(state, iterations) do
    {resp, state} =
      rpc!(state, "measure_scroll", %{"iterations" => iterations, "step_px" => 240.0})

    {:ok, state, resp["samples_ms"],
     %{
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"],
       worst_step: resp["worst_step"]
     }}
  end

  @impl true
  def measure_mode_sweep(state, iterations) do
    {resp, state} = rpc!(state, "measure_mode_sweep", %{"iterations" => iterations})
    {:ok, state, resp["samples_ms"], %{modes_swept: resp["modes_swept"]}}
  end

  @impl true
  def measure_workspace_switch(state, doc_ref, iterations) do
    {resp, state} =
      rpc!(state, "measure_workspace_switch", %{
        "workspace" => doc_ref["workspace"],
        "workspace_b" => doc_ref["workspace_b"],
        "doc_count" => doc_ref["doc_count"],
        "doc_count_b" => doc_ref["doc_count_b"],
        "min_expanded_rows" => doc_ref["doc_count"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"],
     %{
       docs_a: resp["docs_a"],
       docs_b: resp["docs_b"],
       expanded_tree_rows: resp["expanded_tree_rows"],
       painted_tree_rows: resp["painted_tree_rows"]
     }}
  end

  @impl true
  def measure_document_crud(state, doc_ref, iterations) do
    {resp, state} =
      rpc!(state, "measure_document_crud", %{
        "workspace" => doc_ref["workspace"],
        "folder" => doc_ref["folder"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{ops: resp["ops"]}}
  end

  @impl true
  def measure_search(state, doc_ref, spec, iterations) do
    {resp, state} =
      rpc!(state, "measure_search", %{
        "other_resource" => doc_ref["other_doc"],
        "large_resource" => doc_ref["large_doc"],
        "large_bytes" => doc_ref["large_bytes"],
        "query_a" => spec.query_a,
        "query_b" => spec.query_b,
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{hits: resp["hits"], hits_cjk: resp["hits_cjk"]}}
  end

  @impl true
  def measure_sidebar_sweep(state, iterations) do
    {resp, state} = rpc!(state, "measure_sidebar_sweep", %{"iterations" => iterations})
    {:ok, state, resp["samples_ms"], %{views_swept: resp["views_swept"]}}
  end

  @impl true
  def measure_settings_cold_and_warm(state, warm_iters, sweep_iters) do
    {resp, state} =
      rpc!(state, "measure_settings_cold_and_warm", %{
        "warm_iterations" => warm_iters,
        "sweep_iterations" => sweep_iters
      })

    {:ok, state, resp}
  end

  @impl true
  def measure_workspace_dialog_cold_and_warm(state, warm_iters, sweep_iters) do
    {resp, state} =
      rpc!(state, "measure_workspace_dialog_cold_and_warm", %{
        "warm_iterations" => warm_iters,
        "sweep_iterations" => sweep_iters
      })

    {:ok, state, resp}
  end

  @impl true
  def measure_overlays_sweep(state, iterations) do
    {resp, state} = rpc!(state, "measure_overlays_sweep", %{"iterations" => iterations})
    {:ok, state, resp["samples_ms"], %{overlays_swept: resp["overlays_swept"]}}
  end

  @impl true
  def measure_memory(state) do
    {resp, state} = rpc!(state, "memory", %{})
    hwm = (resp["hwm_bytes"] || resp["rss_bytes"] || 0) * 1.0

    {:ok, state, hwm,
     %{
       memory_scope: resp["memory_scope"] || "os_process_vmhwm",
       rss_mib: Float.round((resp["rss_bytes"] || 0) / 1_048_576, 2),
       hwm_mib: Float.round(hwm / 1_048_576, 2)
     }}
  end

  @impl true
  def stop(state) do
    stop_agent_port(state.port_agent)
    :ok
  end

  # ---- Live Desktop spawn + real OAuth 2.0 PKCE + DPoP loopback approval ----

  defp current_port(state), do: Agent.get(state.port_agent, & &1)

  defp stop_current_port(state) do
    port = Agent.get_and_update(state.port_agent, fn p -> {p, nil} end)
    stop_port(port)
  end

  defp stop_agent_port(agent) do
    if is_pid(agent) and Process.alive?(agent) do
      port = Agent.get_and_update(agent, fn p -> {p, nil} end)
      stop_port(port)
      Agent.stop(agent)
    end
  end

  defp spawn_desktop!(bin_path, data_dir, plugin_dir, base_url, oauth_creds) do
    xdg_cache = Path.join(data_dir, "xdg-cache")
    File.mkdir_p!(xdg_cache)

    env = [
      {~c"REFMD_PERF_HARNESS", ~c"1"},
      {~c"REFMD_PERF_DATA_DIR", String.to_charlist(data_dir)},
      {~c"REFMD_PERF_SERVER", String.to_charlist(base_url)},
      {~c"REFMD_PLUGIN_DIR", String.to_charlist(plugin_dir)},
      {~c"XDG_CACHE_HOME", String.to_charlist(xdg_cache)}
    ]

    port =
      Port.open({:spawn_executable, bin_path}, [
        :binary,
        :exit_status,
        {:line, 4_194_304},
        {:env, env}
      ])

    deadline = System.monotonic_time(:millisecond) + 60_000
    event = recv_json_event!(port, deadline)

    ready =
      case event do
        %{"event" => "oauth_url", "url" => oauth_url} ->
          unless is_map(oauth_creds) do
            stop_port(port)
            raise "Desktop cold_boot unexpectedly requested OAuth instead of resuming session"
          end

          approve_oauth_loopback!(base_url, oauth_url, oauth_creds.email, oauth_creds.password)
          ev2 = recv_json_event!(port, deadline)

          unless ev2["event"] == "ready" do
            stop_port(port)
            raise "Desktop perf-harness unexpected event after OAuth: #{inspect(ev2)}"
          end

          ev2

        %{"event" => "ready"} = r ->
          r

        other ->
          stop_port(port)
          raise "Desktop perf-harness unexpected startup event: #{inspect(other)}"
      end

    {port, ready}
  end

  # Completes the real Phoenix browser login + `/oauth/consent` approval and
  # follows the authorization code redirect into Desktop's loopback callback.
  defp approve_oauth_loopback!(base_url, oauth_url, email, password) do
    {:ok, _} = Application.ensure_all_started(:req)

    # 1. GET /login/password?email=... for initial session cookie + CSRF token
    login_url = "#{base_url}/login/password?email=#{URI.encode_www_form(email)}"
    resp1 = Req.get!(login_url, redirect: false)
    cookies = update_cookies(%{}, resp1.headers)
    csrf1 = extract_input_value!(resp1.body, "_csrf_token")

    # 2. POST /login/password to establish authenticated session cookie
    resp2 =
      Req.post!("#{base_url}/login/password",
        form: [email: email, password: password, _csrf_token: csrf1],
        headers: [{"cookie", cookie_header(cookies)}],
        redirect: false
      )

    unless resp2.status in [302, 303] do
      raise "Desktop OAuth login failed (status=#{resp2.status}): #{String.slice(to_string(resp2.body), 0, 300)}"
    end

    cookies = update_cookies(cookies, resp2.headers)

    # 3. GET oauth_url (authorize endpoint -> renders consent page)
    resp3 =
      Req.get!(oauth_url,
        headers: [{"cookie", cookie_header(cookies)}],
        redirect: false
      )

    cookies = update_cookies(cookies, resp3.headers)

    callback_url =
      cond do
        resp3.status in [302, 303] ->
          first_header!(resp3.headers, "location")

        resp3.status == 200 ->
          digest = extract_input_value!(resp3.body, "digest")
          csrf3 = extract_input_value!(resp3.body, "_csrf_token")
          uri = URI.parse(oauth_url)
          return_to = uri.path <> if(uri.query, do: "?" <> uri.query, else: "")

          resp4 =
            Req.post!("#{base_url}/oauth/consent",
              form: [
                digest: digest,
                decision: "approve",
                return_to: return_to,
                _csrf_token: csrf3
              ],
              headers: [{"cookie", cookie_header(cookies)}],
              redirect: false
            )

          unless resp4.status in [302, 303] do
            raise "Desktop OAuth consent POST failed (status=#{resp4.status})"
          end

          cookies = update_cookies(cookies, resp4.headers)
          next_loc = first_header!(resp4.headers, "location")
          next_url = resolve_url(base_url, next_loc)

          resp5 =
            Req.get!(next_url,
              headers: [{"cookie", cookie_header(cookies)}],
              redirect: false
            )

          unless resp5.status in [302, 303] do
            raise "Desktop OAuth authorize post-consent failed (status=#{resp5.status})"
          end

          first_header!(resp5.headers, "location")

        true ->
          raise "Desktop OAuth authorize returned unexpected status=#{resp3.status}"
      end

    # 4. Deliver authorization code + state + iss to Desktop's loopback listener
    cb_resp = Req.get!(callback_url, redirect: false)

    unless cb_resp.status in 200..399 do
      raise "Desktop OAuth loopback callback failed (status=#{cb_resp.status})"
    end

    :ok
  end

  defp extract_input_value!(html, name) when is_binary(html) do
    regex_a = ~r/name="#{Regex.escape(name)}"[^>]*\bvalue="([^"]+)"/
    regex_b = ~r/value="([^"]+)"[^>]*\bname="#{Regex.escape(name)}"/

    case Regex.run(regex_a, html, capture: :all_but_first) ||
           Regex.run(regex_b, html, capture: :all_but_first) do
      [val] -> val
      _ -> raise "Could not extract form input #{inspect(name)} from HTML"
    end
  end

  defp update_cookies(jar, headers) do
    headers
    |> Map.get("set-cookie", [])
    |> List.wrap()
    |> Enum.reduce(jar, fn raw, acc ->
      case String.split(raw, ";", parts: 2) do
        [pair | _] ->
          case String.split(String.trim(pair), "=", parts: 2) do
            [k, v] when k != "" -> Map.put(acc, k, v)
            _ -> acc
          end

        _ ->
          acc
      end
    end)
  end

  defp cookie_header(jar) do
    Enum.map_join(jar, "; ", fn {k, v} -> "#{k}=#{v}" end)
  end

  defp first_header!(headers, key) do
    case Map.get(headers, key) do
      [v | _] -> v
      v when is_binary(v) -> v
      other -> raise "Missing HTTP header #{inspect(key)} (got #{inspect(other)})"
    end
  end

  defp resolve_url(base_url, "/" <> _ = path), do: base_url <> path
  defp resolve_url(_base_url, full), do: full

  defp rpc!(state, cmd, params) do
    port = current_port(state) || raise "Desktop perf-harness port is not running"
    id = state.next_id
    payload = Map.merge(params, %{"id" => id, "cmd" => cmd})
    Port.command(port, JSON.encode!(payload) <> "\n")
    deadline = System.monotonic_time(:millisecond) + 180_000
    reply = recv_json_reply!(port, id, deadline)

    unless reply["ok"] == true do
      raise "Desktop perf-harness cmd #{cmd} failed: #{inspect(reply)}"
    end

    {reply["result"], %{state | next_id: id + 1}}
  end

  defp stop_port(nil), do: :ok

  defp stop_port(port) do
    if Port.info(port) != nil do
      os_pid =
        case Port.info(port, :os_pid) do
          {:os_pid, pid} -> pid
          _ -> nil
        end

      try do
        Port.command(port, JSON.encode!(%{"id" => -1, "cmd" => "quit"}) <> "\n")
      rescue
        _ -> :ok
      end

      receive do
        {^port, {:exit_status, _}} -> :ok
      after
        1_500 ->
          if is_integer(os_pid) do
            System.cmd("kill", ["-TERM", Integer.to_string(os_pid)], stderr_to_stdout: true)

            receive do
              {^port, {:exit_status, _}} -> :ok
            after
              1_500 ->
                System.cmd("kill", ["-KILL", Integer.to_string(os_pid)], stderr_to_stdout: true)
            end
          end

          try do
            Port.close(port)
          rescue
            _ -> :ok
          end
      end
    end
  end

  defp recv_json_event!(port, deadline) do
    remaining = max(deadline - System.monotonic_time(:millisecond), 0)

    receive do
      {^port, {:data, {:eol, line}}} ->
        case JSON.decode(line) do
          {:ok, %{"event" => _} = map} -> map
          _ -> recv_json_event!(port, deadline)
        end

      {^port, {:exit_status, code}} ->
        raise "Desktop perf-harness exited prematurely with status #{code}"
    after
      remaining ->
        stop_port(port)
        raise "Timed out waiting for Desktop perf-harness event"
    end
  end

  defp recv_json_reply!(port, wanted_id, deadline) do
    remaining = max(deadline - System.monotonic_time(:millisecond), 0)

    receive do
      {^port, {:data, {:eol, line}}} ->
        case JSON.decode(line) do
          {:ok, %{"id" => ^wanted_id} = map} -> map
          _ -> recv_json_reply!(port, wanted_id, deadline)
        end

      {^port, {:exit_status, code}} ->
        raise "Desktop perf-harness exited during RPC #{wanted_id} with status #{code}"
    after
      remaining ->
        stop_port(port)
        raise "Timed out waiting for Desktop perf-harness RPC reply #{wanted_id}"
    end
  end
end
