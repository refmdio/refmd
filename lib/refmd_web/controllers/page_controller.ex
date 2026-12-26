defmodule RefmdWeb.PageController do
  use RefmdWeb, :controller

  # Base64url-unpadded encoding of a 16-byte protocol Id is always 22 chars.
  @id_pattern ~r/\A[A-Za-z0-9_-]{22}\z/
  @settings_page_pattern ~r/\A[a-z0-9:_-]{1,64}\z/

  def home(conn, _params) do
    render_web_client(conn)
  end

  def settings(conn, %{"page" => page}) do
    if Regex.match?(@settings_page_pattern, page) do
      render_web_client(conn)
    else
      conn |> put_status(:not_found) |> text("Not found")
    end
  end

  def settings(conn, _params) do
    render_web_client(conn)
  end

  def workspace(conn, %{"workspace" => workspace}) do
    if Regex.match?(@id_pattern, workspace) do
      render_web_client(conn)
    else
      conn |> put_status(:not_found) |> text("Not found")
    end
  end

  def document(conn, %{"workspace" => workspace, "document" => document}) do
    if Regex.match?(@id_pattern, workspace) and Regex.match?(@id_pattern, document) do
      render_web_client(conn)
    else
      conn |> put_status(:not_found) |> text("Not found")
    end
  end

  @rekindle_generation_pattern ~r/\A\/\/ Rekindle generation: ([0-9a-f]{32})\r?\n/

  defp render_web_client(conn) do
    if Application.get_env(:refmd, :web_client_enabled, true) do
      {modulepreloads, wasm_preloads} = web_preload_assets()

      conn
      |> put_resp_header(
        "cache-control",
        "private, no-cache, no-store, max-age=0, must-revalidate"
      )
      |> put_resp_header("cdn-cache-control", "no-store")
      |> assign(:web_modulepreloads, modulepreloads)
      |> assign(:web_wasm_preloads, wasm_preloads)
      |> render(:home)
    else
      conn
      |> put_status(:not_found)
      |> text("Web client is disabled on this server.")
    end
  end

  defp web_preload_assets do
    if Application.get_env(:refmd, RefmdWeb.Endpoint)[:code_reloader] == true do
      {[], []}
    else
      root = Rekindle.Phoenix.public_root(:refmd)
      entry_path = Path.join(root, "entry.js")

      case File.stat(entry_path, time: :posix) do
        {:ok, %{mtime: entry_mtime}} ->
          static_dir = Path.dirname(RefmdWeb.Endpoint.static_path("/rekindle/entry.js"))
          cache_key = {__MODULE__, :web_preload_assets}

          case :persistent_term.get(cache_key, nil) do
            {^entry_path, ^entry_mtime, ^static_dir, preloads} ->
              preloads

            _ ->
              preloads = resolve_web_preload_assets(root, entry_path, static_dir)
              :persistent_term.put(cache_key, {entry_path, entry_mtime, static_dir, preloads})
              preloads
          end

        {:error, _} ->
          {[], []}
      end
    end
  end

  defp resolve_web_preload_assets(root, entry_path, static_dir) do
    with {:ok, contents} <- File.read(entry_path),
         [_, generation] <- Regex.run(@rekindle_generation_pattern, contents) do
      gen_dir = Path.join([root, "web", generation])
      prefix = static_dir <> "/web/#{generation}"

      modulepreloads =
        for rel <- ["app.js", "main.js"],
            File.regular?(Path.join(gen_dir, rel)),
            do: "#{prefix}/#{rel}"

      wasm_preloads =
        for rel <- ["main_bg.wasm", "app_bg.wasm"],
            File.regular?(Path.join(gen_dir, rel)),
            do: "#{prefix}/#{rel}"

      {modulepreloads, wasm_preloads}
    else
      _ -> {[], []}
    end
  end
end
