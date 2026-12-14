defmodule RefmdWeb.Plugs.RateLimit do
  @moduledoc """
  Limits the rate of requests that guess secrets or send mail: sign-in,
  registration, login codes, token requests, and guest registration. Each is
  limited per client address and, where the request names one, per email
  address. Account lookups by email address are limited per client address,
  so that they cannot enumerate the users of a server quickly. A request over a limit receives 429 with `retry-after`.

  Behind a reverse proxy, set `config :refmd, :behind_proxy, true` so that
  the client address is the last entry of `x-forwarded-for`, which the proxy
  appends.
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
    {"POST", "/oauth/token"} => :token,
    {"POST", "/api/guests"} => :guest,
    {"POST", "/api/guests/link"} => :guest,
    {"GET", "/api/accounts"} => :lookup,
    {"POST", "/api/git-relay/token"} => :git_relay
  }

  # {scale in milliseconds, limit} per address, and per email address.
  @limits %{
    sign_in: {{@minute, 20}, {15 * @minute, 10}},
    mail: {{@minute, 10}, {60 * @minute, 5}},
    account_security: {{@minute, 20}, nil},
    account_mail: {{@minute, 10}, nil},
    token: {{@minute, 60}, nil},
    guest: {{@minute, 20}, nil},
    # Members who may add members invite and look up many addresses at once;
    # each invited address receives at most five emails an hour.
    invitation: {{@minute, 100}, nil},
    lookup: {{@minute, 100}, nil},
    git_relay: {{@minute, 30}, nil}
  }

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts) do
    # The router matches path segments, so `/login/code/` and `//login/code`
    # reach the same action as `/login/code`; limits use the segments too.
    path = "/" <> Enum.join(conn.path_info, "/")

    case Map.fetch(@routes, {conn.method, path}) do
      {:ok, class} -> limit(conn, class, path)
      :error -> conn
    end
  end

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
    forwarded =
      if Application.get_env(:refmd, :behind_proxy, false) do
        conn
        |> get_req_header("x-forwarded-for")
        |> Enum.flat_map(&String.split(&1, ","))
        |> List.last()
      end

    case forwarded do
      nil -> conn.remote_ip |> :inet.ntoa() |> to_string()
      value -> String.trim(value)
    end
  end
end
