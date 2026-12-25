defmodule PerfHarness.BrowserCDP do
  @moduledoc false
  # Application-agnostic Playwright + Chrome DevTools Protocol (CDP) session
  # helper for Rekindle Web applications.
  #
  # - Captures true wire transfer bytes across Page + Dedicated Workers via
  #   Page CDP + BrowserContext HTTP `content-length`, with caller-supplied
  #   `exclude_url_substrings` (zero RefMD-specific URL hardcoding).
  # - Attaches to Dedicated Worker targets via `Target.setAutoAttach`
  #   (`flatten: false` + `Target.sendMessageToTarget`) so
  #   `Network.emulateNetworkConditions` throttles BOTH Page AND Worker
  #   WebSocket/HTTP fetches, and supports `Network.setBypassServiceWorker`.
  # - Records uncaught page errors and failed WebSocket handshakes.

  alias Playwright.{Browser, BrowserContext, BrowserType, CDPSession, Page, Worker}

  defstruct [:browser, :context, :page, :cdp, :net_agent, :err_agent, :worker_agent]

  @spec launch(keyword()) :: %__MODULE__{}
  def launch(opts \\ []) do
    executable = Keyword.get(opts, :chromium_path, find_chromium!())
    viewport = Keyword.get(opts, :viewport, %{width: 1200, height: 800})
    permissions = Keyword.get(opts, :permissions, ["clipboard-read", "clipboard-write"])
    exclude_urls = Keyword.get(opts, :exclude_url_substrings, [])

    {:ok, _} = Application.ensure_all_started(:playwright)
    {:ok, _sup} = ensure_playwright_started()

    browser =
      BrowserType.launch!(
        Playwright.chromium(Playwright.instance()),
        headless: true,
        executable_path: executable,
        args: [
          "--enable-webgl",
          "--use-gl=angle",
          "--use-angle=swiftshader",
          "--enable-unsafe-swiftshader",
          "--disable-gpu-sandbox",
          "--no-sandbox"
        ]
      )

    context =
      Browser.new_context!(
        browser,
        viewport: viewport,
        permissions: permissions
      )

    page = BrowserContext.new_page!(context)
    cdp = BrowserContext.new_cdp_session!(context, page)

    {:ok, net_agent} =
      Agent.start_link(fn ->
        %{
          active: false,
          exclude_urls: exclude_urls,
          bytes: 0,
          excluded_bytes: 0,
          files: 0,
          urls: MapSet.new(),
          req_urls: %{},
          items: [],
          ctx_responses: %{}
        }
      end)

    {:ok, err_agent} = Agent.start_link(fn -> %{page_errors: [], ws_failures: []} end)

    {:ok, worker_agent} =
      Agent.start_link(fn ->
        %{
          sessions: MapSet.new(),
          throttle: nil,
          cache_disabled: false,
          bypass_sw: false,
          next_id: 1
        }
      end)

    Page.on(page, "pageerror", fn err ->
      if Process.alive?(err_agent) do
        Agent.update(err_agent, fn s -> %{s | page_errors: [inspect(err) | s.page_errors]} end)
      end
    end)

    # Capture true wire Content-Length across BOTH Page and Dedicated Workers.
    BrowserContext.on(context, "response", fn resp ->
      if Process.alive?(net_agent) and Agent.get(net_agent, & &1.active) do
        url = Playwright.Response.url(resp)

        cl =
          try do
            headers = Playwright.Response.all_headers!(resp)

            case Map.get(headers, "content-length") do
              s when is_binary(s) ->
                case Integer.parse(s) do
                  {n, _} when n > 0 -> n
                  _ -> nil
                end

              _ ->
                nil
            end
          rescue
            _ -> nil
          end

        if is_binary(url) and is_integer(cl) do
          Agent.update(net_agent, fn
            %{active: true} = s ->
              %{s | ctx_responses: Map.put(s.ctx_responses, url, cl)}

            s ->
              s
          end)
        end
      end
    end)

    CDPSession.send!(cdp, "Network.enable", %{})

    CDPSession.on(cdp, "Network.responseReceived", fn params ->
      req_id = Map.get(params, "requestId")
      url = get_in(params, ["response", "url"])

      if is_binary(url) and Process.alive?(net_agent) do
        Agent.update(net_agent, fn
          %{active: true} = s ->
            %{
              s
              | urls: MapSet.put(s.urls, url),
                req_urls:
                  if(is_binary(req_id), do: Map.put(s.req_urls, req_id, url), else: s.req_urls)
            }

          s ->
            s
        end)
      end
    end)

    CDPSession.on(cdp, "Network.loadingFinished", fn params ->
      req_id = Map.get(params, "requestId")
      bytes = round(Map.get(params, "encodedDataLength", 0) || 0)

      if Process.alive?(net_agent) do
        Agent.update(net_agent, fn
          %{active: true} = s ->
            url = Map.get(s.req_urls, req_id, "")

            if excluded_url?(url, s.exclude_urls) do
              %{s | excluded_bytes: s.excluded_bytes + bytes}
            else
              %{
                s
                | bytes: s.bytes + bytes,
                  files: s.files + 1,
                  items: [{URI.parse(url).path || url, bytes} | s.items]
              }
            end

          s ->
            s
        end)
      end
    end)

    CDPSession.on(cdp, "Network.webSocketHandshakeResponseReceived", fn params ->
      status = get_in(params, ["response", "status"])

      if is_integer(status) and status != 101 and Process.alive?(err_agent) do
        Agent.update(err_agent, fn s ->
          %{s | ws_failures: [%{status: status, params: params} | s.ws_failures]}
        end)
      end
    end)

    # Auto-attach to Dedicated Workers (`flatten: false`) so we can send
    # `Network.enable` and `Network.emulateNetworkConditions` directly to EVERY
    # worker session via `Target.sendMessageToTarget`.
    CDPSession.on(cdp, "Target.attachedToTarget", fn params ->
      sid = Map.get(params, "sessionId")
      waiting? = Map.get(params, "waitingForDebugger", false)

      if is_binary(sid) and Process.alive?(worker_agent) do
        {throttle, cache_disabled, bypass_sw} =
          Agent.get_and_update(worker_agent, fn s ->
            {{s.throttle, s.cache_disabled, s.bypass_sw},
             %{s | sessions: MapSet.put(s.sessions, sid)}}
          end)

        send_to_worker(cdp, worker_agent, sid, "Network.enable", %{})

        if cache_disabled do
          send_to_worker(cdp, worker_agent, sid, "Network.setCacheDisabled", %{
            "cacheDisabled" => true
          })
        end

        if bypass_sw do
          send_to_worker(cdp, worker_agent, sid, "Network.setBypassServiceWorker", %{
            "bypass" => true
          })
        end

        if is_map(throttle) do
          send_to_worker(cdp, worker_agent, sid, "Network.emulateNetworkConditions", throttle)
        end

        if waiting? do
          send_to_worker(cdp, worker_agent, sid, "Runtime.runIfWaitingForDebugger", %{})
        end
      end
    end)

    CDPSession.on(cdp, "Target.detachedFromTarget", fn params ->
      sid = Map.get(params, "sessionId")

      if is_binary(sid) and Process.alive?(worker_agent) do
        Agent.update(worker_agent, fn s ->
          %{s | sessions: MapSet.delete(s.sessions, sid)}
        end)
      end
    end)

    try do
      CDPSession.send!(cdp, "Target.setAutoAttach", %{
        "autoAttach" => true,
        "waitForDebuggerOnStart" => true,
        "flatten" => false
      })
    rescue
      _ -> :ok
    end

    %__MODULE__{
      browser: browser,
      context: context,
      page: page,
      cdp: cdp,
      net_agent: net_agent,
      err_agent: err_agent,
      worker_agent: worker_agent
    }
  end

  @doc """
  Starts counting wire bytes (clears browser cache, disables HTTP cache, and
  bypasses Service Workers so reload transfers are 100% cold).
  """
  @spec start_cold_transfer_capture(%__MODULE__{}, keyword()) :: :ok
  def start_cold_transfer_capture(%__MODULE__{} = session, opts \\ []) do
    CDPSession.send!(session.cdp, "Network.clearBrowserCache", %{})
    CDPSession.send!(session.cdp, "Network.setCacheDisabled", %{"cacheDisabled" => true})
    set_bypass_service_worker(session, true)

    Agent.update(session.net_agent, fn s ->
      exclude = Keyword.get(opts, :exclude_url_substrings, s.exclude_urls)

      %{
        active: true,
        exclude_urls: exclude,
        bytes: 0,
        excluded_bytes: 0,
        files: 0,
        urls: MapSet.new(),
        req_urls: %{},
        items: [],
        ctx_responses: %{}
      }
    end)

    :ok
  end

  @spec stop_cold_transfer_capture(%__MODULE__{}, boolean()) :: map()
  def stop_cold_transfer_capture(%__MODULE__{} = session, keep_cache_disabled? \\ false) do
    %{
      bytes: page_bytes,
      excluded_bytes: excluded_bytes,
      exclude_urls: exclude_urls,
      files: page_files,
      urls: page_urls,
      items: page_items,
      ctx_responses: ctx_responses
    } =
      Agent.get_and_update(session.net_agent, fn s -> {s, %{s | active: false}} end)

    {worker_bytes, worker_files, worker_items} =
      collect_worker_transfer_bytes(session.page, page_urls, ctx_responses, exclude_urls)

    unless keep_cache_disabled? do
      CDPSession.send!(session.cdp, "Network.setCacheDisabled", %{"cacheDisabled" => false})
    end

    top_urls =
      (page_items ++ worker_items)
      |> Enum.sort_by(fn {_path, sz} -> -sz end)
      |> Enum.take(6)
      |> Enum.map(fn {path, sz} -> "#{path}:#{Float.round(sz / 1_048_576, 2)}MiB" end)

    %{
      total_bytes: page_bytes + worker_bytes,
      page_bytes: page_bytes,
      worker_bytes: worker_bytes,
      excluded_bytes: excluded_bytes,
      files: page_files + worker_files,
      worker_files: worker_files,
      top_urls: top_urls
    }
  end

  @doc """
  Applies CDP network throttling (`latency` in ms, `downloadThroughput` and
  `uploadThroughput` in bytes/sec) to BOTH the Page target AND EVERY attached
  (and future) Dedicated Worker target. Pass `nil` to disable throttling.
  """
  @spec set_network_throttling(%__MODULE__{}, map() | nil) :: :ok
  def set_network_throttling(%__MODULE__{} = session, nil) do
    clear = %{
      "offline" => false,
      "latency" => 0,
      "downloadThroughput" => -1,
      "uploadThroughput" => -1
    }

    sessions =
      Agent.get_and_update(session.worker_agent, fn s ->
        {MapSet.to_list(s.sessions), %{s | throttle: nil}}
      end)

    CDPSession.send!(session.cdp, "Network.emulateNetworkConditions", clear)

    Enum.each(sessions, fn sid ->
      send_to_worker(
        session.cdp,
        session.worker_agent,
        sid,
        "Network.emulateNetworkConditions",
        clear
      )
    end)

    :ok
  end

  def set_network_throttling(%__MODULE__{} = session, %{} = profile) do
    params = %{
      "offline" => Map.get(profile, :offline, false),
      "latency" => Map.get(profile, :latency_ms, 100),
      "downloadThroughput" => Map.get(profile, :download_bps, 6_250_000),
      "uploadThroughput" => Map.get(profile, :upload_bps, 2_500_000)
    }

    sessions =
      Agent.get_and_update(session.worker_agent, fn s ->
        {MapSet.to_list(s.sessions), %{s | throttle: params}}
      end)

    CDPSession.send!(session.cdp, "Network.emulateNetworkConditions", params)

    Enum.each(sessions, fn sid ->
      send_to_worker(
        session.cdp,
        session.worker_agent,
        sid,
        "Network.emulateNetworkConditions",
        params
      )
    end)

    :ok
  end

  @spec set_bypass_service_worker(%__MODULE__{}, boolean()) :: :ok
  def set_bypass_service_worker(%__MODULE__{} = session, bypass?) do
    sessions =
      Agent.get_and_update(session.worker_agent, fn s ->
        {MapSet.to_list(s.sessions), %{s | bypass_sw: bypass?}}
      end)

    try do
      CDPSession.send!(session.cdp, "Network.setBypassServiceWorker", %{"bypass" => bypass?})
    rescue
      _ -> :ok
    end

    Enum.each(sessions, fn sid ->
      send_to_worker(
        session.cdp,
        session.worker_agent,
        sid,
        "Network.setBypassServiceWorker",
        %{"bypass" => bypass?}
      )
    end)

    :ok
  end

  @spec clear_browser_cache(%__MODULE__{}) :: :ok
  def clear_browser_cache(%__MODULE__{} = session) do
    CDPSession.send!(session.cdp, "Network.clearBrowserCache", %{})
    :ok
  end

  @spec set_cache_disabled(%__MODULE__{}, boolean()) :: :ok
  def set_cache_disabled(%__MODULE__{} = session, disabled?) do
    sessions =
      Agent.get_and_update(session.worker_agent, fn s ->
        {MapSet.to_list(s.sessions), %{s | cache_disabled: disabled?}}
      end)

    if disabled? do
      CDPSession.send!(session.cdp, "Network.clearBrowserCache", %{})
    end

    CDPSession.send!(session.cdp, "Network.setCacheDisabled", %{"cacheDisabled" => disabled?})

    Enum.each(sessions, fn sid ->
      send_to_worker(
        session.cdp,
        session.worker_agent,
        sid,
        "Network.setCacheDisabled",
        %{"cacheDisabled" => disabled?}
      )
    end)

    set_bypass_service_worker(session, disabled?)
    :ok
  end

  @spec errors(%__MODULE__{}) :: %{page_errors: list(), ws_failures: list()}
  def errors(%__MODULE__{} = session) do
    Agent.get(session.err_agent, & &1)
  end

  @spec attached_worker_count(%__MODULE__{}) :: non_neg_integer()
  def attached_worker_count(%__MODULE__{} = session) do
    Agent.get(session.worker_agent, &MapSet.size(&1.sessions))
  end

  @spec measure_js_and_ua_memory(%__MODULE__{}) :: {float(), map()}
  def measure_js_and_ua_memory(%__MODULE__{} = session) do
    CDPSession.send!(session.cdp, "Performance.enable", %{})
    %{"metrics" => metrics} = CDPSession.send!(session.cdp, "Performance.getMetrics", %{})
    by_name = Map.new(metrics, fn %{"name" => k, "value" => v} -> {k, v} end)
    js_used = Map.get(by_name, "JSHeapUsedSize", 0.0) * 1.0
    js_total = Map.get(by_name, "JSHeapTotalSize", 0.0) * 1.0

    ua_mem =
      try do
        Page.evaluate!(
          session.page,
          """
          async () => {
            if (self.crossOriginIsolated && performance.measureUserAgentSpecificMemory) {
              const res = await performance.measureUserAgentSpecificMemory();
              return res.bytes || 0;
            }
            return 0;
          }
          """
        )
      rescue
        _ -> 0
      end

    {reported, scope} =
      if is_number(ua_mem) and ua_mem > 0,
        do: {ua_mem * 1.0, "ua_js_wasm_workers"},
        else: {js_used, "js_heap_only"}

    {reported,
     %{
       memory_scope: scope,
       ua_total_mib: Float.round(if(is_number(ua_mem), do: ua_mem, else: 0) / 1_048_576, 2),
       js_heap_used_mib: Float.round(js_used / 1_048_576, 2),
       js_heap_total_mib: Float.round(js_total / 1_048_576, 2)
     }}
  end

  @spec close(%__MODULE__{}) :: :ok
  def close(%__MODULE__{} = session) do
    try do
      BrowserContext.close!(session.context)
      Browser.close!(session.browser)
    rescue
      _ -> :ok
    end

    for agent <- [session.net_agent, session.err_agent, session.worker_agent] do
      if is_pid(agent) and Process.alive?(agent), do: Agent.stop(agent)
    end

    :ok
  end

  defp send_to_worker(cdp, worker_agent, sid, method, params) do
    msg_id =
      Agent.get_and_update(worker_agent, fn s -> {s.next_id, %{s | next_id: s.next_id + 1}} end)

    payload = JSON.encode!(%{"id" => msg_id, "method" => method, "params" => params})

    try do
      CDPSession.send!(cdp, "Target.sendMessageToTarget", %{
        "sessionId" => sid,
        "message" => payload
      })
    rescue
      _ -> :ok
    end
  end

  defp excluded_url?(url, patterns) when is_binary(url) and is_list(patterns) do
    Enum.any?(patterns, &String.contains?(url, &1))
  end

  defp excluded_url?(_, _), do: false

  defp collect_worker_transfer_bytes(page, seen_urls, ctx_responses, exclude_urls) do
    workers =
      try do
        Page.workers(page) || []
      rescue
        _ -> []
      end

    {bytes, files, items, _seen} =
      Enum.reduce(workers, {0, 0, [], seen_urls}, fn worker, {b_acc, f_acc, i_acc, urls} ->
        entries =
          try do
            Worker.evaluate!(
              worker,
              """
              () => performance.getEntriesByType('resource').map(e => ({
                name: e.name,
                bytes: (e.transferSize && e.transferSize > 0) ? e.transferSize : (e.encodedBodySize || 0)
              }))
              """
            ) || []
          rescue
            _ -> []
          end

        Enum.reduce(entries, {b_acc, f_acc, i_acc, urls}, fn entry, {b, f, it, u} ->
          name = entry["name"]

          sz =
            case Map.get(ctx_responses, name) do
              cl when is_integer(cl) and cl > 0 -> cl
              _ -> round(entry["bytes"] || 0)
            end

          if is_binary(name) and sz > 0 and not MapSet.member?(u, name) and
               not excluded_url?(name, exclude_urls) do
            path = URI.parse(name).path || name
            {b + sz, f + 1, [{path, sz} | it], MapSet.put(u, name)}
          else
            {b, f, it, u}
          end
        end)
      end)

    {bytes, files, items} =
      Enum.reduce(ctx_responses, {bytes, files, items}, fn {url, cl}, {b, f, it} ->
        path = URI.parse(url).path || url

        already_seen? =
          MapSet.member?(seen_urls, url) or
            Enum.any?(it, fn {p, _} -> p == path end) or
            excluded_url?(url, exclude_urls)

        if not already_seen? and cl > 0 do
          {b + cl, f + 1, [{path, cl} | it]}
        else
          {b, f, it}
        end
      end)

    {bytes, files, items}
  end

  defp ensure_playwright_started do
    case Process.whereis(Playwright.Supervisor) do
      nil -> Playwright.Supervisor.start_link()
      pid -> {:ok, pid}
    end
  end

  defp find_chromium! do
    System.find_executable("chromium") ||
      System.find_executable("google-chrome") ||
      raise "No Chromium binary found in PATH for PerfHarness.BrowserCDP"
  end
end
