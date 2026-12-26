defmodule RefmdWeb.Plugs.StaticCache do
  @moduledoc """
  Sets deterministic HTTP `Cache-Control` and `CDN-Cache-Control` headers on
  static assets served by `Plug.Static`.

  Content-addressed assets (immutable Rekindle generations, hashed web fonts
  and official plugins, and Phoenix digested `-<32-hex>.<ext>` bundles) receive
  `public, max-age=31536000, immutable`.

  Mutable entrypoints and root metadata (`/rekindle/entry.js`, `/sw.js`,
  `/manifest.webmanifest`, `/favicon.ico`, `/robots.txt`, and unhashed static
  files) receive `no-cache, max-age=0, must-revalidate` plus RFC 9213
  `cdn-cache-control: no-store` so reverse-proxy CDNs (such as Cloudflare)
  never cache stale selectors while browser Service Workers and conditional
  `ETag` revalidation continue to work.
  """

  @behaviour Plug

  import Plug.Conn

  @immutable_cache_control "public, max-age=31536000, immutable"
  @revalidate_cache_control "no-cache, max-age=0, must-revalidate"

  @hex32_pattern ~r/\A[0-9a-f]{32}\z/
  @hashed_font_pattern ~r/\A[0-9a-f]{32}\.otf\z/
  @hashed_plugin_pattern ~r/\A[0-9a-f]{32}\.wasm\z/
  @digested_file_pattern ~r/-[0-9a-f]{32}\.[^\/]+\z/

  @static_dirs ~w(css fonts images nvim schemas)
  @root_mutable_files ~w(sw.js manifest.webmanifest favicon.ico robots.txt)

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{method: method} = conn, _opts) when method in ["GET", "HEAD"] do
    case classify_path(conn.path_info) do
      :ignore ->
        conn

      policy ->
        register_before_send(conn, fn sent_conn ->
          if sent_conn.status in [200, 206, 304] do
            apply_policy(sent_conn, policy)
          else
            sent_conn
          end
        end)
    end
  end

  def call(conn, _opts), do: conn

  defp apply_policy(conn, :immutable) do
    conn
    |> put_resp_header("cache-control", @immutable_cache_control)
    |> delete_resp_header("cdn-cache-control")
  end

  defp apply_policy(conn, :revalidate) do
    conn
    |> put_resp_header("cache-control", @revalidate_cache_control)
    |> put_resp_header("cdn-cache-control", "no-store")
  end

  @doc false
  @spec classify_path([String.t()]) :: :immutable | :revalidate | :ignore
  def classify_path(["rekindle", "web", generation, _ | _]) do
    if Regex.match?(@hex32_pattern, generation), do: :immutable, else: :revalidate
  end

  def classify_path(["rekindle", "entry.js"]), do: :revalidate

  def classify_path(["rekindle", file]) do
    if digested_file?(file), do: :immutable, else: :revalidate
  end

  def classify_path(["fonts", "web", file]) do
    if Regex.match?(@hashed_font_pattern, file) or digested_file?(file),
      do: :immutable,
      else: :revalidate
  end

  def classify_path(["plugins", "web", file]) do
    if Regex.match?(@hashed_plugin_pattern, file) or digested_file?(file),
      do: :immutable,
      else: :revalidate
  end

  def classify_path([file]) when file in @root_mutable_files do
    :revalidate
  end

  def classify_path([dir | rest]) when dir in @static_dirs and rest != [] do
    if digested_file?(List.last(rest)), do: :immutable, else: :revalidate
  end

  def classify_path(_), do: :ignore

  defp digested_file?(file) when is_binary(file),
    do: Regex.match?(@digested_file_pattern, file)
end
