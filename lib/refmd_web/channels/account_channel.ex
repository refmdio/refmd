defmodule RefmdWeb.AccountChannel do
  @moduledoc """
  The channel of an account's own scope (`docs/sync.md`, sections 4 and 11.1).

  A user joins the scope of the account bound to it. A user without a binding,
  or one that resets its account with `{"reset": true}`, may instead join the
  scope of a new account identifier: one that has no stored objects and is
  bound to no user. The first submission that the server stores in that scope
  binds the user to it.

  The reply to a join lists the workspaces the account is a member of, and a
  `workspaces` event repeats the list whenever it changes (section 4.2).
  """

  use Phoenix.Channel

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Accounts.Invitations
  alias Refmd.Repo
  alias Refmd.Sync.{Memberships, Scopes}
  alias RefmdWeb.ScopeStream

  @impl true
  def join("account:" <> encoded, params, socket) do
    with {:ok, account} <- ScopeStream.decode_id(encoded),
         {:ok, claiming?} <- authorize(account, params, socket),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, if(claiming?, do: :creating, else: :joined)) do
      if not claiming?, do: watch_account(account)

      socket =
        socket
        |> assign(:claiming, claiming?)
        |> ScopeStream.start(:account, account, ScopeStream.after_position(params), fn _ ->
          true
        end)

      workspaces = if claiming?, do: [], else: Memberships.list(account)
      {:ok, workspaces_body(workspaces), socket}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  # The bound account, or a new account identifier for a user that has none
  # or resets its account.
  defp authorize(account, params, socket) do
    bound = socket.assigns.account

    cond do
      bound == account -> {:ok, false}
      (bound == nil or params["reset"] == true) and unclaimed?(account) -> {:ok, true}
      true -> :error
    end
  end

  defp unclaimed?(account) do
    stored? =
      from(o in "objects",
        where: o.scope_kind == "account" and o.scope_id == ^account,
        select: 1,
        limit: 1
      )
      |> Repo.exists?()

    not stored? and match?({:error, _}, Accounts.get_user_by_account(account))
  end

  @impl true
  def handle_in("submit", {:binary, submission}, socket) do
    {:account, account} = socket.assigns.scope
    result = Scopes.submit(:account, account, submission, account)

    case {result, socket.assigns.claiming} do
      {{:ok, _}, true} ->
        case bind(socket.assigns.user_id, account) do
          :ok ->
            watch_account(account)
            socket = socket |> assign(:claiming, false) |> assign(:account, account)
            ScopeStream.reply_submission(socket, result)

          :error ->
            {:reply, {:error, %{reason: "forbidden", index: 0}}, socket}
        end

      _ ->
        ScopeStream.reply_submission(socket, result)
    end
  end

  def handle_in("dismiss_invitation", %{"email" => email, "workspace" => workspace}, socket) do
    {:account, account} = socket.assigns.scope

    with false <- socket.assigns.claiming,
         {:ok, workspace} <- ScopeStream.decode_id(workspace) do
      Invitations.dismiss(account, email, workspace)
      {:reply, :ok, socket}
    else
      _ -> {:reply, {:error, %{reason: "invalid"}}, socket}
    end
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  # Binds the user to the account it created, and accepts the invitations of
  # its email address.
  defp bind(user_id, account) do
    with {:ok, user} <- Accounts.get_user(user_id),
         {:ok, user} <- Accounts.bind_account(user, account) do
      Invitations.accept(user.email, account)
      :ok
    else
      _ -> :error
    end
  end

  # Follows the account's memberships and accepted invitations.
  defp watch_account(account) do
    Phoenix.PubSub.subscribe(Refmd.PubSub, Memberships.topic(account))
    Phoenix.PubSub.subscribe(Refmd.PubSub, Invitations.topic(account))
    send(self(), :invitations)
  end

  defp workspaces_body(workspaces) do
    %{workspaces: Enum.map(workspaces, &Base.url_encode64(&1, padding: false))}
  end

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}
  def handle_info({:stored, entries}, socket), do: {:noreply, ScopeStream.stored(socket, entries)}

  def handle_info(:invitations, socket) do
    {:account, account} = socket.assigns.scope
    Enum.each(Invitations.accepted_for(account), &push_invitation(socket, &1))
    {:noreply, socket}
  end

  def handle_info(:memberships_changed, socket) do
    {:account, account} = socket.assigns.scope
    push(socket, "workspaces", workspaces_body(Memberships.list(account)))
    # The account may now add members to a workspace with invitations.
    send(self(), :invitations)
    {:noreply, socket}
  end

  def handle_info({:invitation_accepted, invitation}, socket) do
    push_invitation(socket, invitation)
    {:noreply, socket}
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  # Invitations recorded before invitations were signed carry no grant, and
  # clients cannot act on them.
  defp push_invitation(_socket, %{grant: nil}), do: :ok

  defp push_invitation(socket, invitation) do
    push(socket, "invitation_accepted", %{
      email: to_string(invitation.email),
      account: Base.url_encode64(invitation.accepted_account, padding: false),
      workspace: Base.url_encode64(invitation.workspace, padding: false),
      invitation: Base.url_encode64(invitation.grant, padding: false)
    })
  end
end
