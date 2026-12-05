defmodule RefmdWeb.PublicationController do
  @moduledoc """
  Publishing documents and serving published pages (`docs/sync.md`,
  section 8.4). Published pages are served without scripts, from the origin
  configured for publications when one is set.
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.Publications

  def publish(conn, %{"request" => request, "title" => title, "markdown" => markdown})
      when is_binary(request) and is_binary(title) and is_binary(markdown) do
    with {:ok, request} <- Base.decode64(request),
         {:ok, slug} <- Publications.publish(request, title, markdown) do
      json(conn, %{slug: slug, url: public_url(slug)})
    else
      error -> failure(conn, error)
    end
  end

  def publish(conn, _params), do: failure(conn, :invalid)

  def withdraw(conn, %{"request" => request}) when is_binary(request) do
    with {:ok, request} <- Base.decode64(request),
         {:ok, _} <- wrap(Publications.withdraw(request)) do
      send_resp(conn, 204, "")
    else
      error -> failure(conn, error)
    end
  end

  def withdraw(conn, _params), do: failure(conn, :invalid)

  def show(conn, %{"slug" => slug}) do
    with true <- publication_host?(conn),
         {:ok, %{} = publication} <- Publications.get(slug) do
      conn
      |> put_resp_header(
        "content-security-policy",
        "default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
      )
      |> put_resp_header("x-content-type-options", "nosniff")
      |> put_resp_header("referrer-policy", "no-referrer")
      |> put_resp_content_type("text/html")
      |> send_resp(200, page(publication))
    else
      _ -> not_published(conn)
    end
  end

  # A complete page in the visitor's language, under the same policy as
  # published pages, without links into the client's origin.
  defp not_published(conn) do
    locale = Gettext.get_locale(RefmdWeb.Gettext)
    message = gettext("This page is not published.")
    escape = &(&1 |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string())

    conn
    |> put_resp_header(
      "content-security-policy",
      "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
    |> put_resp_header("x-content-type-options", "nosniff")
    |> put_resp_header("referrer-policy", "no-referrer")
    |> put_resp_content_type("text/html")
    |> send_resp(404, """
    <!doctype html>
    <html lang="#{escape.(locale)}">
    <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{escape.(message)}</title>
    <style>body { max-width: 46rem; margin: 4rem auto; padding: 0 1rem; font: 16px/1.6 system-ui, sans-serif; }
    @media (prefers-color-scheme: dark) { body { background: #0d1117; color: #f0f6fc; } }</style>
    </head>
    <body><p>#{escape.(message)}</p></body>
    </html>
    """)
  end

  # With a separate origin configured, pages are served only there, so that
  # published content never shares the web client's origin.
  defp publication_host?(conn) do
    case Application.get_env(:refmd, :publication_url) do
      nil -> true
      url -> URI.parse(url).host == conn.host
    end
  end

  defp page(publication) do
    title = Phoenix.HTML.html_escape(publication.title) |> Phoenix.HTML.safe_to_string()

    """
    <!doctype html>
    <html lang="und">
    <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{title}</title>
    <style>
    body { max-width: 46rem; margin: 2rem auto; padding: 0 1rem; font: 16px/1.6 system-ui, sans-serif; color: #1f2328; }
    pre, code { font-family: ui-monospace, monospace; } pre { overflow-x: auto; padding: 1rem; background: #f6f8fa; }
    img { max-width: 100%; } table { border-collapse: collapse; } td, th { border: 1px solid #d0d7de; padding: .3rem .6rem; }
    @media (prefers-color-scheme: dark) { body { background: #0d1117; color: #e6edf3; } pre { background: #161b22; } }
    </style>
    </head>
    <body><main>
    #{publication.html}
    </main></body>
    </html>
    """
  end

  defp public_url(slug) do
    base = Application.get_env(:refmd, :publication_url) || RefmdWeb.Endpoint.url()
    base <> "/p/" <> slug
  end

  defp wrap({:ok, value}), do: {:ok, value}
  defp wrap(:ok), do: {:ok, nil}
  defp wrap(error), do: error

  defp failure(conn, {:error, reason})
       when reason in [:forbidden, :expired, :invalid_signer, :replayed, :deleted],
       do: conn |> put_status(403) |> json(%{error: to_string(reason)})

  defp failure(conn, {:error, :not_found}),
    do: conn |> put_status(404) |> json(%{error: "not_found"})

  defp failure(conn, {:error, :too_large}),
    do: conn |> put_status(413) |> json(%{error: "too_large"})

  defp failure(conn, _), do: conn |> put_status(400) |> json(%{error: "invalid"})
end
