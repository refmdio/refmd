defmodule RefmdWeb.PushController do
  use RefmdWeb, :controller

  alias Refmd.Push

  def vapid_key(conn, _params) do
    case Push.vapid_public_key() do
      nil -> json(conn, %{enabled: false, public_key: nil})
      key -> json(conn, %{enabled: true, public_key: key})
    end
  end

  def create(conn, params) do
    user = conn.assigns.current_user

    case Push.subscribe(user.id, params) do
      :ok ->
        conn |> put_status(:created) |> json(%{status: "subscribed"})

      {:error, _reason} ->
        conn |> put_status(:unprocessable_entity) |> json(%{error: "invalid_subscription"})
    end
  end

  def delete(conn, %{"endpoint" => endpoint}) when is_binary(endpoint) do
    user = conn.assigns.current_user
    :ok = Push.unsubscribe(user.id, endpoint)
    json(conn, %{status: "unsubscribed"})
  end

  def delete(conn, _params) do
    conn |> put_status(:bad_request) |> json(%{error: "missing_endpoint"})
  end
end
