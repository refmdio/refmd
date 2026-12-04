defmodule RefmdWeb.WorkspaceChannel do
  @moduledoc """
  The channel of a workspace for the devices of its members
  (`docs/sync.md`, sections 4 and 5).
  """

  use Phoenix.Channel

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Scopes}
  alias RefmdWeb.ScopeStream

  @authorization_entry 16
  @account_record 1

  # A user whose first client has not yet created its account has no
  # workspaces.
  @impl true
  def join("workspace:" <> _encoded, _params, %{assigns: %{account: nil}}),
    do: {:error, %{reason: "forbidden"}}

  def join("workspace:" <> encoded, params, socket) do
    account = socket.assigns.account

    with {:ok, workspace} <- ScopeStream.decode_id(encoded),
         :ok <- authorize(workspace, account) do
      visible? = fn object ->
        object.recipient_guest == nil and object.recipient_account in [nil, account]
      end

      socket =
        ScopeStream.start(
          socket,
          :workspace,
          workspace,
          ScopeStream.after_position(params),
          visible?
        )

      {:ok, socket}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  # Members join; anyone may join a workspace that does not exist yet, to
  # submit its creation entry.
  defp authorize(workspace, account) do
    case Scopes.view(:workspace, workspace) do
      {:ok, nil} -> if exists?(workspace), do: :error, else: :ok
      {:ok, view} -> if member?(view, account), do: :ok, else: :error
      _ -> :error
    end
  end

  defp exists?(workspace) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  defp member?(view, account) do
    view
    |> Protocol.workspace_view_state()
    |> Map.fetch!(:members)
    |> Enum.any?(fn {member, _role, _permissions} -> member == account end)
  end

  @impl true
  def handle_in("submit", {:binary, submission}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    ScopeStream.reply_submission(
      socket,
      Scopes.submit(:workspace, workspace, submission, socket.assigns.account)
    )
  end

  def handle_in("account_records", {:binary, <<account::binary-size(16), from::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    if principal?(workspace, account) do
      records =
        from(o in "objects",
          where:
            o.scope_kind == "account" and o.scope_id == ^account and
              o.object_type == @account_record,
          order_by: o.position,
          offset: ^from,
          select: {o.position, o.stored_at, o.object_type, o.bytes}
        )
        |> Repo.all()
        |> Enum.map(fn {position, stored, type, bytes} ->
          {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond),
           type, bytes}
        end)

      {:reply, {:ok, {:binary, Codec.encode_batch(records, true)}}, socket}
    else
      {:reply, {:error, %{reason: "forbidden"}}, socket}
    end
  end

  def handle_in("resource", {:binary, <<resource::binary-size(16)>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    account = socket.assigns.account

    objects =
      from(o in "objects",
        where: o.scope_kind == "workspace" and o.scope_id == ^workspace and is_nil(o.deleted_at),
        where: fragment("? = ANY(?)", ^resource, o.resource_ids),
        where:
          is_nil(o.recipient_guest) and
            (is_nil(o.recipient_account) or o.recipient_account == ^account),
        order_by: o.position,
        select: {o.position, o.stored_at, o.object_type, o.bytes}
      )
      |> Repo.all()
      |> Enum.map(fn {position, stored, type, bytes} ->
        {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
         bytes}
      end)

    {:reply, {:ok, {:binary, Codec.encode_batch(objects, true)}}, socket}
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  # The accounts an entry of the workspace has named, whose logs its
  # principals need to verify signers.
  defp principal?(workspace, account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where:
        o.object_type == @authorization_entry and fragment("? = ANY(?)", ^account, o.account_ids),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}

  def handle_info({:stored, entries}, socket) do
    socket = ScopeStream.stored(socket, entries)

    # A principal removed by an entry loses the channel at once.
    if Enum.any?(entries, &(&1.type == @authorization_entry)) and not still_member?(socket) do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  defp still_member?(socket) do
    {:workspace, workspace} = socket.assigns.scope

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil -> member?(view, socket.assigns.account)
      _ -> false
    end
  end
end
