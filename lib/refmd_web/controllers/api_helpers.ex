defmodule RefmdWeb.ApiHelpers do
  @moduledoc """
  Shared JSON error responses, ID/timestamp encoding, and workspace manager
  authorization helpers for `/api/*` controllers.
  """

  import Plug.Conn, only: [put_status: 2]
  import Phoenix.Controller, only: [json: 2]

  @doc "Encodes a 16-byte binary identifier as unpadded base64url."
  def encode_id(nil), do: nil
  def encode_id(id), do: Base.url_encode64(id, padding: false)

  @doc "Formats a DateTime or NaiveDateTime as ISO 8601."
  def to_iso(%DateTime{} = dt), do: DateTime.to_iso8601(dt)

  def to_iso(%NaiveDateTime{} = ndt),
    do: ndt |> DateTime.from_naive!("Etc/UTC") |> DateTime.to_iso8601()

  def to_iso(_), do: nil

  @doc """
  Checks that the signed-in user in `conn` is a manager (holds `ManageMembers`)
  of the base64url-encoded `workspace`.
  """
  def workspace_manager(conn, encoded) when is_binary(encoded) do
    account = conn.assigns.current_user.account_id

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         true <- is_binary(account) and Refmd.Sync.Memberships.manager?(workspace, account) do
      {:ok, workspace}
    else
      false -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  def workspace_manager(_conn, _encoded), do: {:error, :invalid}

  def bad_request(conn), do: conn |> put_status(400) |> json(%{error: "invalid"})
  def forbidden(conn), do: conn |> put_status(403) |> json(%{error: "forbidden"})
  def not_found(conn), do: conn |> put_status(404) |> json(%{error: "not_found"})
  def too_large(conn), do: conn |> put_status(413) |> json(%{error: "too_large"})
  def rate_limited(conn), do: conn |> put_status(429) |> json(%{error: "rate_limited"})

  def unprocessable(conn, reason) when is_atom(reason),
    do: conn |> put_status(422) |> json(%{error: Atom.to_string(reason)})

  def unprocessable(conn, reason) when is_binary(reason),
    do: conn |> put_status(422) |> json(%{error: reason})
end
