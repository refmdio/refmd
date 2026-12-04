defmodule RefmdWeb.AccountChannel do
  @moduledoc """
  The channel of an account's own scope (`docs/sync.md`, section 4).
  """

  use Phoenix.Channel

  alias Refmd.Sync.Scopes
  alias RefmdWeb.ScopeStream

  @impl true
  def join("account:" <> encoded, params, socket) do
    with {:ok, account} <- ScopeStream.decode_id(encoded),
         true <- account == socket.assigns.account do
      {:ok,
       ScopeStream.start(socket, :account, account, ScopeStream.after_position(params), fn _ ->
         true
       end)}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  @impl true
  def handle_in("submit", {:binary, submission}, socket) do
    {:account, account} = socket.assigns.scope
    ScopeStream.reply_submission(socket, Scopes.submit(:account, account, submission, account))
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}
  def handle_info({:stored, entries}, socket), do: {:noreply, ScopeStream.stored(socket, entries)}
  def handle_info(_message, socket), do: {:noreply, socket}
end
