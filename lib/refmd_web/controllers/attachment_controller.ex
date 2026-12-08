defmodule RefmdWeb.AttachmentController do
  @moduledoc """
  Uploads and downloads of attachment chunks by members (`docs/sync.md`,
  section 12).
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.{Attachments, Guests, Memberships}

  def put_chunk(conn, params) do
    with {:ok, workspace, attachment, index} <- target(conn, params),
         {:ok, data, conn} <-
           read_body(conn, length: Attachments.max_chunk(), read_length: 64 * 1024),
         :ok <-
           Attachments.put_chunk(
             workspace,
             attachment,
             index,
             data,
             conn.assigns.current_user.account_id
           ) do
      send_resp(conn, 204, "")
    else
      {:more, _, conn} -> conn |> put_status(413) |> json(%{error: "too_large"})
      {:error, :too_large} -> conn |> put_status(413) |> json(%{error: "too_large"})
      {:error, :quota} -> conn |> put_status(507) |> json(%{error: "quota"})
      {:error, :forbidden} -> conn |> put_status(403) |> json(%{error: "forbidden"})
      _ -> conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  def get_chunk(conn, params) do
    with {:ok, workspace, attachment, index} <- target(conn, params),
         {:ok, data} <- Attachments.get_chunk(workspace, attachment, index) do
      conn |> put_resp_content_type("application/octet-stream") |> send_resp(200, data)
    else
      {:error, :forbidden} -> conn |> put_status(403) |> json(%{error: "forbidden"})
      {:error, :not_found} -> conn |> put_status(404) |> json(%{error: "not_found"})
      _ -> conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  def guest_put_chunk(conn, params) do
    with {:ok, workspace, attachment, index, _link, certificate, entry} <-
           guest_target(conn, params),
         :ok <- if(entry.level == :edit, do: :ok, else: {:error, :forbidden}),
         {:ok, data, conn} <-
           read_body(conn, length: Attachments.max_chunk(), read_length: 64 * 1024),
         :ok <-
           Attachments.put_chunk(workspace, attachment, index, data, certificate) do
      send_resp(conn, 204, "")
    else
      {:more, _, conn} -> conn |> put_status(413) |> json(%{error: "too_large"})
      {:error, :too_large} -> conn |> put_status(413) |> json(%{error: "too_large"})
      {:error, :quota} -> conn |> put_status(507) |> json(%{error: "quota"})
      {:error, :forbidden} -> conn |> put_status(403) |> json(%{error: "forbidden"})
      _ -> conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  def guest_get_chunk(conn, params) do
    with {:ok, workspace, attachment, index, link, certificate, _entry} <-
           guest_target(conn, params),
         true <- Attachments.guest_may_read?(workspace, link, certificate, attachment),
         {:ok, data} <- Attachments.get_chunk(workspace, attachment, index) do
      conn |> put_resp_content_type("application/octet-stream") |> send_resp(200, data)
    else
      false -> conn |> put_status(403) |> json(%{error: "forbidden"})
      {:error, :forbidden} -> conn |> put_status(403) |> json(%{error: "forbidden"})
      {:error, :not_found} -> conn |> put_status(404) |> json(%{error: "not_found"})
      _ -> conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  defp guest_target(conn, %{
         "workspace" => workspace,
         "attachment" => attachment,
         "index" => index
       }) do
    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(workspace, padding: false),
         {:ok, <<_::128>> = attachment} <- Base.url_decode64(attachment, padding: false),
         {index, ""} when index >= 0 <- Integer.parse(index),
         {:ok, token} <- bearer_token(conn),
         {:ok, {^workspace, link, certificate}} <- RefmdWeb.GuestToken.verify(token),
         {:ok, entry} <- Guests.active_link(workspace, link) do
      {:ok, workspace, attachment, index, link, certificate, entry}
    else
      _ -> {:error, :forbidden}
    end
  end

  defp bearer_token(conn) do
    case get_req_header(conn, "authorization") do
      ["Bearer " <> token] when token != "" -> {:ok, token}
      _ -> {:error, :forbidden}
    end
  end

  defp target(conn, %{"workspace" => workspace, "attachment" => attachment, "index" => index}) do
    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(workspace, padding: false),
         {:ok, <<_::128>> = attachment} <- Base.url_decode64(attachment, padding: false),
         {index, ""} when index >= 0 <- Integer.parse(index),
         :ok <- member(conn.assigns.current_user, workspace) do
      {:ok, workspace, attachment, index}
    else
      {:error, :forbidden} -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  defp member(%{account_id: <<_::128>> = account}, workspace) do
    if Memberships.member?(workspace, account), do: :ok, else: {:error, :forbidden}
  end

  defp member(_user, _workspace), do: {:error, :forbidden}
end
