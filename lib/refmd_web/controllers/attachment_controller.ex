defmodule RefmdWeb.AttachmentController do
  @moduledoc """
  Uploads and downloads of attachment chunks by members and guests
  (`docs/sync.md`, section 12).
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.{Attachments, Guests, Memberships}
  alias RefmdWeb.ScopeStream

  def put_chunk(conn, params) do
    with {:ok, workspace, attachment, index} <- member_target(conn, params) do
      store_chunk(conn, workspace, attachment, index, conn.assigns.current_user.account_id)
    else
      error -> chunk_error(conn, error)
    end
  end

  def get_chunk(conn, params) do
    with {:ok, workspace, attachment, index} <- member_target(conn, params) do
      fetch_chunk(conn, workspace, attachment, index)
    else
      error -> chunk_error(conn, error)
    end
  end

  def guest_put_chunk(conn, params) do
    with {:ok, workspace, attachment, index, _link, certificate, entry} <-
           guest_target(conn, params),
         :ok <- if(entry.level == :edit, do: :ok, else: {:error, :forbidden}) do
      store_chunk(conn, workspace, attachment, index, certificate)
    else
      error -> chunk_error(conn, error)
    end
  end

  def guest_get_chunk(conn, params) do
    with {:ok, workspace, attachment, index, link, certificate, _entry} <-
           guest_target(conn, params),
         true <- Attachments.guest_may_read?(workspace, link, certificate, attachment) do
      fetch_chunk(conn, workspace, attachment, index)
    else
      false -> chunk_error(conn, {:error, :forbidden})
      error -> chunk_error(conn, error)
    end
  end

  defp store_chunk(conn, workspace, attachment, index, actor) do
    with {:ok, data, conn} <-
           read_body(conn, length: Attachments.max_chunk(), read_length: 64 * 1024),
         :ok <- Attachments.put_chunk(workspace, attachment, index, data, actor) do
      send_resp(conn, 204, "")
    else
      {:more, _, conn} -> conn |> put_status(413) |> json(%{error: "too_large"})
      error -> chunk_error(conn, error)
    end
  end

  defp fetch_chunk(conn, workspace, attachment, index) do
    case Attachments.get_chunk(workspace, attachment, index) do
      {:ok, data} ->
        conn |> put_resp_content_type("application/octet-stream") |> send_resp(200, data)

      error ->
        chunk_error(conn, error)
    end
  end

  defp chunk_error(conn, {:error, :too_large}),
    do: conn |> put_status(413) |> json(%{error: "too_large"})

  defp chunk_error(conn, {:error, :quota}),
    do: conn |> put_status(507) |> json(%{error: "quota"})

  defp chunk_error(conn, {:error, :forbidden}),
    do: conn |> put_status(403) |> json(%{error: "forbidden"})

  defp chunk_error(conn, {:error, :not_found}),
    do: conn |> put_status(404) |> json(%{error: "not_found"})

  defp chunk_error(conn, _),
    do: conn |> put_status(400) |> json(%{error: "invalid"})

  defp parse_chunk_params(%{
         "workspace" => workspace,
         "attachment" => attachment,
         "index" => index
       }) do
    with {:ok, workspace} <- ScopeStream.decode_id(workspace),
         {:ok, attachment} <- ScopeStream.decode_id(attachment),
         {index, ""} when index >= 0 <- Integer.parse(index) do
      {:ok, workspace, attachment, index}
    else
      _ -> {:error, :invalid}
    end
  end

  defp parse_chunk_params(_), do: {:error, :invalid}

  defp guest_target(conn, params) do
    with {:ok, workspace, attachment, index} <- parse_chunk_params(params),
         ["Bearer " <> token] when token != "" <- get_req_header(conn, "authorization"),
         {:ok, {^workspace, link, certificate}} <- RefmdWeb.GuestToken.verify(token),
         {:ok, entry} <- Guests.active_link(workspace, link) do
      {:ok, workspace, attachment, index, link, certificate, entry}
    else
      _ -> {:error, :forbidden}
    end
  end

  defp member_target(conn, params) do
    with {:ok, workspace, attachment, index} <- parse_chunk_params(params),
         :ok <- member(conn.assigns.current_user, workspace) do
      {:ok, workspace, attachment, index}
    end
  end

  defp member(%{account_id: <<_::128>> = account}, workspace) do
    if Memberships.member?(workspace, account), do: :ok, else: {:error, :forbidden}
  end

  defp member(_user, _workspace), do: {:error, :forbidden}
end
