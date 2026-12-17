defmodule RefmdWeb.Plugs.HostGuard do
  @moduledoc """
  Validates the HTTP `Host` header and enforces bidirectional origin isolation
  when a separate publication origin (`REFMD_PUBLICATION_URL`) is configured.

  - Rejects duplicate or malformed `Host` headers (`400 Bad Request`).
  - When `config :refmd, :allowed_hosts` is configured (always set in
    production), rejects requests for unrecognized hosts with
    `421 Misdirected Request`.
  - When `REFMD_PUBLICATION_URL` specifies a host distinct from the application
    host:
    - Requests to the publication host are restricted to `/p/*`, `/robots.txt`,
      and `/favicon.ico`; every other route (`/`, `/login`, `/api/*`,
      `/oauth/*`, `/_refmd/*`, `/rekindle/*`, `/sw.js`, `/socket`, etc.)
      receives `404 Not found`.
    - Requests to `/p/*` on any non-publication host are refused with `404`.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{} = conn, _opts) do
    with :ok <- check_host_header(conn),
         {:ok, host} <- normalize_host(conn.host),
         :ok <- check_allowed_host(host),
         :ok <- check_publication_isolation(host, conn.path_info) do
      %{conn | host: host}
    else
      {:error, :bad_request} ->
        conn
        |> put_resp_content_type("text/plain")
        |> send_resp(400, "Bad request")
        |> halt()

      {:error, :misdirected} ->
        conn
        |> put_resp_content_type("text/plain")
        |> send_resp(421, "Misdirected request")
        |> halt()

      {:error, :not_found} ->
        conn
        |> put_resp_content_type("text/plain")
        |> send_resp(404, "Not found")
        |> halt()
    end
  end

  defp check_host_header(conn) do
    case get_req_header(conn, "host") do
      [] -> :ok
      [_single] -> :ok
      _multiple -> {:error, :bad_request}
    end
  end

  defp normalize_host(host) when is_binary(host) do
    normalized = String.downcase(host)

    cond do
      normalized == "" ->
        {:error, :bad_request}

      String.ends_with?(normalized, ".") ->
        {:error, :bad_request}

      Regex.match?(~r/[\s\/\\@]/, normalized) ->
        {:error, :bad_request}

      true ->
        {:ok, normalized}
    end
  end

  defp normalize_host(_), do: {:error, :bad_request}

  defp check_allowed_host(host) do
    case Application.get_env(:refmd, :allowed_hosts) do
      nil ->
        :ok

      allowed when is_list(allowed) ->
        bare = strip_brackets(host)

        if Enum.any?(allowed, &(strip_brackets(String.downcase(&1)) == bare)) do
          :ok
        else
          {:error, :misdirected}
        end
    end
  end

  defp strip_brackets(host),
    do: host |> String.trim_leading("[") |> String.trim_trailing("]")

  defp check_publication_isolation(host, path_info) do
    case separate_publication_host() do
      nil ->
        :ok

      pub_host ->
        cond do
          host == pub_host and not allowed_on_publication_host?(path_info) ->
            {:error, :not_found}

          host != pub_host and match?(["p" | _], path_info) ->
            {:error, :not_found}

          true ->
            :ok
        end
    end
  end

  defp separate_publication_host do
    with url when is_binary(url) <- Application.get_env(:refmd, :publication_url),
         %URI{host: pub_host} when is_binary(pub_host) and pub_host != "" <- URI.parse(url) do
      pub_host = String.downcase(pub_host)
      app_host = configured_app_host()

      if pub_host != app_host, do: pub_host, else: nil
    else
      _ -> nil
    end
  end

  defp configured_app_host do
    case RefmdWeb.Endpoint.config(:url) do
      opts when is_list(opts) ->
        case Keyword.get(opts, :host) do
          host when is_binary(host) and host != "" -> String.downcase(host)
          _ -> nil
        end

      _ ->
        nil
    end
  end

  defp allowed_on_publication_host?(["p" | _]), do: true
  defp allowed_on_publication_host?(["robots.txt"]), do: true
  defp allowed_on_publication_host?(["sitemap.xml"]), do: true
  defp allowed_on_publication_host?(["favicon.ico"]), do: true
  defp allowed_on_publication_host?(_), do: false
end
