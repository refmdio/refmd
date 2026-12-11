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

  defp render_web_client(conn) do
    if Application.get_env(:refmd, :web_client_enabled, true) do
      render(conn, :home)
    else
      conn
      |> put_status(:not_found)
      |> text("Web client is disabled on this server.")
    end
  end
end
