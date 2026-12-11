defmodule RefmdWeb.GuestController do
  @moduledoc """
  Registers guests that open share links, and tells them the level and
  expiry their certificates state (`docs/sync.md`, section 9.1).
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.Guests
  alias RefmdWeb.ScopeStream

  def register(
        conn,
        %{
          "workspace" => workspace,
          "link" => link,
          "access_token" => token,
          "certificate" => certificate
        } = params
      ) do
    with {:ok, workspace} <- ScopeStream.decode_id(workspace),
         {:ok, link} <- ScopeStream.decode_id(link),
         {:ok, token} <- Base.url_decode64(token, padding: false),
         {:ok, certificate} <- Base.url_decode64(certificate, padding: false),
         {:ok, renewal} <- renewal(params["renewal"]),
         {:ok, hash} <- Guests.register(workspace, link, token, certificate, renewal) do
      json(conn, %{
        token: RefmdWeb.GuestToken.issue(workspace, link, hash),
        certificate: Base.url_encode64(hash, padding: false)
      })
    else
      error -> failure(conn, error, [:revoked, :expired, :full, :registered])
    end
  end

  def register(conn, _params), do: failure(conn, :invalid, [])

  @doc "The level and expiry of a link, which the guest certificate states."
  def link(conn, %{"workspace" => workspace, "link" => link, "access_token" => token}) do
    with {:ok, workspace} <- ScopeStream.decode_id(workspace),
         {:ok, link} <- ScopeStream.decode_id(link),
         {:ok, token} <- Base.url_decode64(token, padding: false),
         {:ok, info} <- Guests.link(workspace, link, token) do
      json(conn, info)
    else
      error -> failure(conn, error, [:revoked, :expired])
    end
  end

  def link(conn, _params), do: failure(conn, :invalid, [])

  defp failure(conn, {:error, reason}, forbidden) do
    cond do
      reason in forbidden -> conn |> put_status(403) |> json(%{error: to_string(reason)})
      reason == :not_found -> conn |> put_status(404) |> json(%{error: "not_found"})
      true -> conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  defp failure(conn, _error, _forbidden),
    do: conn |> put_status(400) |> json(%{error: "invalid"})

  # A registered guest's signed renewal, if it sends one.
  defp renewal(nil), do: {:ok, nil}

  defp renewal(encoded) when is_binary(encoded) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, renewal} -> {:ok, renewal}
      :error -> :error
    end
  end

  defp renewal(_encoded), do: :error
end
