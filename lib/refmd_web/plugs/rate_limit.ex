defmodule RefmdWeb.Plugs.RateLimit do
  @moduledoc """
  Limits the rate of requests that guess secrets or send mail: sign-in,
  registration, login codes, token requests, and guest registration. Each is
  limited per client address and, where the request names one, per email
  address. Account lookups by email address are limited per client address,
  so that they cannot enumerate the users of a server quickly. A request over a limit receives 429 with `retry-after`.

  Client addresses come from `conn.remote_ip`, which `RefmdWeb.Plugs.TrustedProxy`
  rewrites from `x-forwarded-for` only when the real socket peer is in
  `REFMD_TRUSTED_PROXIES`.
  """

  @behaviour Plug

  import Plug.Conn

  @minute 60_000

  # {method, path, class}
  @routes %{
    {"POST", "/login/password"} => :sign_in,
    {"POST", "/login/password/reset/request"} => :mail,
    {"POST", "/login/password/reset"} => :sign_in,
    {"POST", "/register"} => :sign_in,
    {"POST", "/login/code"} => :sign_in,
    {"POST", "/login/passkey/options"} => :sign_in,
    {"POST", "/login/passkey"} => :sign_in,
    {"POST", "/login/code/request"} => :mail,
    {"POST", "/api/invitations"} => :invitation,
    {"POST", "/api/invitations/resend"} => :invitation,
    {"POST", "/api/account/password"} => :account_security,
    {"POST", "/api/account/password/reset/code"} => :account_mail,
    {"POST", "/api/account/email/request"} => :account_mail,
    {"POST", "/api/account/email/confirm"} => :account_security,
    {"POST", "/api/account/delete/code"} => :account_mail,
    {"POST", "/api/account/delete"} => :account_security,
    {"POST", "/api/dbsc/register"} => :dbsc,
    {"POST", "/api/dbsc/refresh"} => :dbsc,
    {"POST", "/api/socket-token"} => :token,
    {"POST", "/api/publications"} => :publication_write,
    {"POST", "/api/publications/withdraw"} => :publication_write,
    {"POST", "/oauth/par"} => :oauth_par,
    {"POST", "/oauth/token"} => :token,
    {"POST", "/oauth/revoke"} => :token,
    {"POST", "/api/guests"} => :guest,
    {"POST", "/api/guests/link"} => :guest,
    {"GET", "/api/accounts"} => :lookup,
    {"GET", "/api/account/handle/available"} => :account_security,
    {"POST", "/api/account/handle"} => :account_security,
    {"POST", "/api/federated-invites"} => :invitation,
    {"POST", "/api/git-relay/token"} => :git_relay
  }

  # {scale in milliseconds, limit} per address, and per email address.
  @limits %{
    sign_in: {{@minute, 20}, {15 * @minute, 10}},
    mail: {{@minute, 10}, {60 * @minute, 5}},
    account_security: {{@minute, 20}, nil},
    account_mail: {{@minute, 10}, nil},
    dbsc: {{@minute, 60}, nil},
    oauth_par: {{@minute, 30}, nil},
    token: {{@minute, 60}, nil},
    guest: {{@minute, 20}, nil},
    publication_write: {{@minute, 30}, nil},
    og_image: {{@minute, 60}, nil},
    # Members who may add members invite and look up many addresses at once;
    # each invited address receives at most five emails an hour.
    invitation: {{@minute, 100}, nil},
    lookup: {{@minute, 100}, nil},
    s2s_lookup: {{@minute, 60}, nil},
    s2s_invite: {{@minute, 30}, nil},
    s2s_presence: {{@minute, 2_400}, nil},
    s2s_general: {{@minute, 300}, nil},
    git_relay: {{@minute, 30}, nil},
    attachment_upload: {{@minute, 240}, nil}
  }

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts) do
    # The router matches path segments, so `/login/code/` and `//login/code`
    # reach the same action as `/login/code`; limits use the segments too.
    path = "/" <> Enum.join(conn.path_info, "/")

    case route_class(conn.method, path, conn.path_info) do
      {:ok, class} -> limit(conn, class, path)
      :error -> conn
    end
  end

  defp route_class("GET", _path, ["p", _slug, "og.png"]), do: {:ok, :og_image}

  defp route_class("GET", _path, ["_refmd", "federation", "v1", "accounts", "resolve"]),
    do: {:ok, :s2s_lookup}

  defp route_class("POST", _path, ["_refmd", "federation", "v1", "invites", _ws]),
    do: {:ok, :s2s_invite}

  defp route_class("PUT", _path, ["_refmd", "federation", "v1", "presence"]),
    do: {:ok, :s2s_presence}

  defp route_class(_method, _path, ["_refmd", "federation" | _rest]),
    do: {:ok, :s2s_general}

  defp route_class("POST", "/login/continue", _segments) do
    if Refmd.Accounts.Config.enabled?(:password), do: {:ok, :sign_in}, else: {:ok, :mail}
  end

  defp route_class("PUT", _path, ["api", "workspaces", _ws, "attachments", _att, "chunks", _idx]),
    do: {:ok, :attachment_upload}

  defp route_class("PUT", _path, [
         "api",
         "guests",
         "workspaces",
         _ws,
         "attachments",
         _att,
         "chunks",
         _idx
       ]),
       do: {:ok, :attachment_upload}

  defp route_class(method, path, _segments), do: Map.fetch(@routes, {method, path})

  defp limit(conn, class, path) do
    {per_address, per_email} = Map.fetch!(@limits, class)
    address = "#{class}:ip:#{client_address(conn)}"

    checks =
      [{address, per_address}] ++
        case {per_email, email(conn)} do
          {{_, _} = limits, email} when is_binary(email) -> [{"#{class}:email:#{email}", limits}]
          _ -> []
        end

    Enum.reduce_while(checks, conn, fn {key, {scale, limit}}, conn ->
      case Refmd.RateLimit.hit(key, scale, limit) do
        {:allow, _count} ->
          {:cont, conn}

        {:deny, retry_after} ->
          retry_secs = Integer.to_string(div(retry_after, 1000) + 1)

          conn =
            conn
            |> put_resp_header("retry-after", retry_secs)
            |> send_rate_limited(path)
            |> halt()

          {:halt, conn}
      end
    end)
  end

  defp send_rate_limited(conn, path) do
    accept = get_req_header(conn, "accept") |> Enum.join(",")

    api? =
      String.starts_with?(path, "/api/") or String.starts_with?(path, "/oauth/") or
        String.starts_with?(path, "/_refmd/") or
        (String.contains?(accept, "application/json") and
           not String.contains?(accept, "text/html"))

    if api? do
      conn
      |> put_resp_content_type("application/json")
      |> send_resp(429, ~s({"error":"rate_limited"}))
    else
      conn
      |> put_resp_content_type("text/html")
      |> send_resp(
        429,
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Too Many Requests</title></head>" <>
          "<body><h1>Too Many Requests</h1><p>Please wait a moment and try again.</p></body></html>"
      )
    end
  end

  defp email(conn) do
    case conn.params do
      %{"email" => email} when is_binary(email) -> email |> String.trim() |> String.downcase()
      _ -> nil
    end
  end

  defp client_address(conn) do
    conn.remote_ip
    |> Attesto.IPAddress.unmap_ipv4()
    |> :inet.ntoa()
    |> to_string()
  end
end
