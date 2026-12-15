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

  Requests to join the account are checked and limited before they are
  stored (section 11.2). An `enrollment_expired` event tells the account's
  devices that a request expired, and a `devices_online` event tells each
  device how many full devices of the account are connected, as they state
  with `{"full": true}` when they join.
  """

  use Phoenix.Channel

  alias Refmd.Accounts
  alias Refmd.Accounts.Invitations
  alias Refmd.Sync.{Enrollments, Memberships, ObjectType, Objects, Scopes}
  alias RefmdWeb.{Presence, ScopeStream}

  require ObjectType

  intercept ["presence_diff"]

  @impl true
  def join("account:" <> encoded, params, socket) do
    with {:ok, account} <- ScopeStream.decode_id(encoded),
         {:ok, claiming?} <- authorize(account, params, socket),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, if(claiming?, do: :creating, else: :joined)) do
      if not claiming? do
        watch_account(account)
        # Devices that state whether they are full devices are counted.
        if Map.has_key?(params, "full"), do: send(self(), {:track, params["full"] == true})
      end

      dag_v2? =
        case Map.get(params, "capabilities") do
          list when is_list(list) -> "dag_v2" in list
          _ -> false
        end

      socket =
        socket
        |> assign(:claiming, claiming?)
        |> assign(:dag_v2, dag_v2?)
        |> ScopeStream.start(:account, account, ScopeStream.after_position(params), fn row ->
          dag_v2? or row.object_type != ObjectType.scoped_keys_delivery_v2()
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
    not Objects.exists?(:account, account) and
      match?({:error, _}, Accounts.get_user_by_account(account))
  end

  @impl true
  def handle_in("submit", {:binary, submission}, socket) do
    {:account, account} = socket.assigns.scope

    case enrollment_requests(account, submission) do
      {:ok, requests} ->
        submit(socket, account, submission, requests)

      {:error, reason, index} ->
        ScopeStream.reply_submission(
          socket,
          {:error, %{reason: reason, index: index, sequence: nil}}
        )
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

  # The requests to join the account in a submission, checked; malformed
  # submissions are left to the scope server to report.
  defp enrollment_requests(account, submission) do
    case Refmd.Sync.Codec.decode_submission(submission) do
      {:ok, objects} -> Enrollments.check(account, objects)
      _ -> {:ok, []}
    end
  end

  defp submit(socket, account, submission, requests) do
    if socket.assigns.claiming and
         not match?({:ok, _}, Accounts.get_active_user(socket.assigns.user_id)) do
      {:reply, {:error, %{reason: "forbidden", index: 0}}, socket}
    else
      result = Scopes.submit(:account, account, submission, account)
      if match?({:ok, _}, result), do: Enrollments.stored(account, requests)

      case {result, socket.assigns.claiming} do
        {{:ok, _}, true} ->
          case Refmd.Accounts.Deletion.bind_and_accept(socket.assigns.user_id, account) do
            :ok ->
              watch_account(account)
              send(self(), {:track, true})
              socket = socket |> assign(:claiming, false) |> assign(:account, account)
              ScopeStream.reply_submission(socket, result)

            :error ->
              Refmd.Accounts.Deletion.cleanup_orphaned_account(account)
              {:reply, {:error, %{reason: "forbidden", index: 0}}, socket}
          end

        _ ->
          ScopeStream.reply_submission(socket, result)
      end
    end
  end

  # Follows the account's memberships, accepted invitations, and federated invites.
  defp watch_account(account) do
    Phoenix.PubSub.subscribe(Refmd.PubSub, Memberships.topic(account))
    Phoenix.PubSub.subscribe(Refmd.PubSub, Invitations.topic(account))
    Phoenix.PubSub.subscribe(Refmd.PubSub, Enrollments.topic(account))
    Phoenix.PubSub.subscribe(Refmd.PubSub, Refmd.Federation.Invites.topic(account))
    send(self(), :invitations)
  end

  # How many full devices of the account are connected to its channel.
  defp devices_online(socket) do
    socket.topic
    |> Presence.list()
    |> Enum.count(fn {_key, %{metas: metas}} -> Enum.any?(metas, & &1.full) end)
  end

  defp workspaces_body(workspaces) do
    %{workspaces: Enum.map(workspaces, &Base.url_encode64(&1, padding: false))}
  end

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}

  def handle_info({:track, full}, socket) do
    key = Base.url_encode64(:crypto.strong_rand_bytes(12), padding: false)
    {:ok, _} = Presence.track(socket, key, %{full: full})
    push(socket, "devices_online", %{full: devices_online(socket)})
    {:noreply, assign(socket, :counted, true)}
  end

  def handle_info({:enrollment_expired, request}, socket) do
    push(socket, "enrollment_expired", %{request: Base.url_encode64(request, padding: false)})
    {:noreply, socket}
  end

  def handle_info({:stored, entries}, socket), do: {:noreply, ScopeStream.stored(socket, entries)}

  def handle_info(:invitations, socket) do
    {:account, account} = socket.assigns.scope
    Enum.each(Invitations.accepted_for(account), &push_invitation(socket, &1))
    # The invitee's own devices learn how many invitations wait for it, and
    # nothing about them (docs/sync.md, section 11.3).
    push(socket, "invitations_waiting", %{count: Invitations.waiting_count(account)})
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

  def handle_info({:federated_invite_received, workspace}, socket) do
    push(socket, "federated_invite_received", %{
      workspace: Base.url_encode64(workspace, padding: false)
    })

    {:noreply, socket}
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  # A device connected or left: each device learns how many full devices of
  # the account are connected now.
  @impl true
  def handle_out("presence_diff", _diff, socket) do
    if socket.assigns[:counted],
      do: push(socket, "devices_online", %{full: devices_online(socket)})

    {:noreply, socket}
  end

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
