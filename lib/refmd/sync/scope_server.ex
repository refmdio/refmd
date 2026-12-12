defmodule Refmd.Sync.ScopeServer do
  @moduledoc """
  Serializes the submissions of one scope and holds its verified view.

  Correctness does not depend on this process being unique across nodes: every
  submission runs in a database transaction that takes an advisory lock on the
  scope and first brings the view up to the scope's last stored position. The
  view is a cache that is rebuilt from the stored objects whenever it may
  differ from them.
  """

  use GenServer, restart: :transient

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType, Scopes}

  require ObjectType

  @idle_timeout :timer.minutes(10)

  defstruct [
    :kind,
    :id,
    :view,
    :library,
    position: 0,
    accounts: MapSet.new(),
    subscribed: MapSet.new()
  ]

  def start_link({kind, id}) do
    GenServer.start_link(__MODULE__, {kind, id}, name: Scopes.via(kind, id))
  end

  @impl true
  def init({kind, id}), do: {:ok, %__MODULE__{kind: kind, id: id}, @idle_timeout}

  @impl true
  def handle_call({:submit, submission, principal}, _from, state) do
    {reply, state} = submit(state, submission, principal)
    {:reply, reply, state, @idle_timeout}
  end

  def handle_call(:view, _from, state) do
    case ensure_view(state) do
      {:ok, state} -> {:reply, {:ok, state.view}, state, @idle_timeout}
      {:error, reason} -> {:reply, {:error, reason}, %{state | view: nil}, @idle_timeout}
    end
  end

  @impl true
  def handle_info({:account_updated, account}, %{kind: :workspace, view: view} = state)
      when view != nil do
    with {:ok, account_view} <- Scopes.view(:account, account) do
      Protocol.workspace_view_update_account(view, account_view)
    end

    {:noreply, state, @idle_timeout}
  end

  def handle_info({:account_updated, _}, state), do: {:noreply, state, @idle_timeout}
  def handle_info(:timeout, state), do: {:stop, :normal, state}

  ## Submissions

  defp submit(state, submission, principal) do
    with {:ok, objects} <- decode(submission),
         :not_found <- existing_positions(state, objects) do
      store(state, submission, objects, principal)
    else
      {:existing, positions} -> {{:ok, positions}, state}
      {:error, _} = error -> {error, state}
    end
  end

  defp decode(submission) do
    case Codec.decode_submission(submission) do
      {:ok, objects} -> {:ok, objects}
      :too_large -> {:error, rejection(:too_large, 0, nil)}
      :error -> {:error, rejection(:invalid, 0, nil)}
    end
  end

  # A resubmission of a stored submission is answered with its positions.
  defp existing_positions(state, objects) do
    digests = Enum.map(objects, &Codec.digest/1)

    found =
      from(o in "objects",
        where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
        where: o.digest in ^digests,
        select: {o.digest, o.position}
      )
      |> Repo.all()
      |> Map.new()

    if map_size(found) == length(digests) and digests != [] do
      {:existing, Enum.map(digests, &Map.fetch!(found, &1))}
    else
      :not_found
    end
  end

  defp store(state, submission, objects, principal, attempts \\ 3) do
    # Everything that needs other processes happens before the transaction,
    # which then only checks that no other node stored objects meanwhile.
    with {:ok, state} <- ensure_view(state),
         {:ok, creator} <- creator_view(state, principal),
         :ok <- attachments_present(state, objects) do
      case transaction(state, submission, objects, creator, principal) do
        {:ok, {positions, state, admitted}} ->
          state = track_accounts(state, admitted)
          post_store(state, admitted)
          broadcast(state, positions, objects, admitted)
          cleanup_if_deleted(state, admitted)
          {{:ok, positions}, state}

        {:error, {:quota, state}} ->
          {{:error, rejection(:quota, 0, nil)}, state}

        {:error, {:rejected, %{reason: :pending}, state}}
        when attempts > 1 and state.view != nil ->
          # A principal's account log may have grown since the view was built.
          refresh_accounts(state)
          store(state, submission, objects, principal, attempts - 1)

        {:error, {:rejected, rejection, state}} ->
          {{:error, rejection}, state}

        # Another node stored objects meanwhile, possibly this submission.
        {:error, :stale} when attempts > 1 ->
          case existing_positions(state, objects) do
            {:existing, positions} -> {{:ok, positions}, state}
            :not_found -> store(state, submission, objects, principal, attempts - 1)
          end

        {:error, _} ->
          # The view may hold objects that were not stored.
          {{:error, rejection(:pending, 0, nil)}, undo(state, objects)}
      end
    else
      {:error, %{reason: _} = rejection} -> {{:error, rejection}, state}
      {:error, _} -> {{:error, rejection(:pending, 0, nil)}, reset(state)}
    end
  rescue
    error in Postgrex.Error ->
      # A concurrent identical resubmission is answered with its positions.
      case unique_violation?(error) and existing_positions(state, objects) do
        {:existing, positions} ->
          {{:ok, positions}, undo(state, objects)}

        _ ->
          reason = if unique_violation?(error), do: :duplicate, else: :invalid
          {{:error, rejection(reason, 0, nil)}, undo(state, objects)}
      end
  end

  defp reset(state), do: %{state | view: nil, position: 0, library: library()}

  # The loaded build of the native protocol library. Views are resources of
  # the build that made them, so a view made before the development code
  # reloader loaded the library again is rebuilt. The Elixir module can stay
  # the same while the library changes, so development builds compare the
  # library file itself; other builds never reload it.
  @reloadable Application.compile_env(:refmd, :reload_protocol_library, false)

  if @reloadable do
    defp library do
      path = Path.join(:code.priv_dir(:refmd), "native/refmd_nif.so")

      case File.stat(path, time: :posix) do
        {:ok, %{mtime: mtime, size: size}} -> {mtime, size}
        {:error, _} -> nil
      end
    end
  else
    defp library, do: :loaded
  end

  # Only authorization entries, resource keys, link keys, and guest
  # certificates change a server view; a failed submission without them
  # leaves the view as it was, so it need not be rebuilt.
  defp undo(state, objects) do
    view_types = ObjectType.workspace_state_types()

    if Enum.any?(objects, fn {type, _bytes} -> type in view_types end),
      do: reset(state),
      else: state
  end

  # An attachment manifest is stored only once the server holds the chunks it
  # names (docs/sync.md, section 12). Chunks cannot change once uploaded, so
  # the check runs before the transaction and the view never sees a manifest
  # whose chunks are missing.
  defp attachments_present(%{kind: :workspace, id: workspace}, objects) do
    objects
    |> Enum.with_index()
    |> Enum.find_value(:ok, fn
      {{ObjectType.attachment_manifest(), bytes}, index} ->
        case Refmd.Sync.Attachments.check_manifest(workspace, bytes) do
          :ok -> nil
          :too_large -> {:error, rejection(:too_large, index, nil)}
          :pending -> {:error, rejection(:pending, index, nil)}
        end

      _ ->
        nil
    end)
  end

  defp attachments_present(_state, _objects), do: :ok

  defp mark_attachments(%{kind: :workspace, id: workspace}, objects, positions) do
    for {{ObjectType.attachment_manifest(), bytes}, position} <- Enum.zip(objects, positions),
        {:ok, attachment, _, _, _} <- [Protocol.attachment_manifest_check(bytes, [])] do
      Refmd.Sync.Attachments.mark_referenced(workspace, attachment, position)
    end

    :ok
  end

  defp mark_attachments(_state, _objects, _positions), do: :ok

  # The account view of the creator of a workspace that has no view yet.
  defp creator_view(%{kind: :workspace, view: nil}, principal),
    do: Scopes.view(:account, principal)

  defp creator_view(_state, _principal), do: {:ok, nil}

  defp transaction(state, submission, objects, creator, principal) do
    Repo.transaction(fn ->
      lock(state)
      last = last_position(state)
      if last != state.position, do: Repo.rollback(:stale)
      added = Enum.sum(for {_type, bytes} <- objects, do: byte_size(bytes))

      # The view has not yet evaluated the submission, so it needs no reset.
      if Refmd.Sync.Quotas.check(state.kind, state.id, added, principal) != :ok,
        do: Repo.rollback({:quota, state})

      case evaluate(state, submission, creator) do
        {:ok, admitted, state} ->
          # A content header that repeats a stored one with other bytes is a
          # duplicate (docs/sync.md, section 6); checked before inserting, so
          # the view is kept when only content was submitted.
          if index = duplicate_index(state, objects, admitted),
            do:
              Repo.rollback({:rejected, rejection(:duplicate, index, nil), undo(state, objects)})

          positions =
            insert(
              state,
              objects,
              admitted,
              last,
              added,
              if(state.kind == :workspace, do: principal)
            )

          mark_attachments(state, objects, positions)
          {positions, %{state | position: last + length(objects)}, admitted}

        {:error, rejection, state} ->
          Repo.rollback({:rejected, rejection, state})
      end
    end)
  end

  defp duplicate_index(state, objects, admitted) do
    headers =
      for {{object, summary}, index} <- Enum.with_index(Enum.zip(objects, admitted)),
          summary.header_sequence != nil do
        {index, List.first(summary.resources), summary.signer_certificate,
         summary.header_sequence, Codec.digest(object)}
      end

    if headers == [] do
      nil
    else
      resources = Enum.map(headers, &elem(&1, 1))
      signers = Enum.map(headers, &elem(&1, 2))
      sequences = Enum.map(headers, &elem(&1, 3))

      stored =
        from(o in "objects",
          where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
          where:
            fragment(
              "(?, ?, ?) IN (SELECT * FROM unnest(?::bytea[], ?::bytea[], ?::bigint[]))",
              o.resource_id,
              o.signer_certificate,
              o.header_sequence,
              type(^resources, {:array, :binary}),
              type(^signers, {:array, :binary}),
              type(^sequences, {:array, :integer})
            ),
          select: {o.resource_id, o.signer_certificate, o.header_sequence, o.digest}
        )
        |> Repo.all()
        |> Map.new(fn {resource, signer, sequence, digest} ->
          {{resource, signer, sequence}, digest}
        end)

      Enum.reduce_while(headers, stored, fn {index, resource, signer, sequence, digest}, seen ->
        key = {resource, signer, sequence}

        case Map.fetch(seen, key) do
          {:ok, ^digest} -> {:cont, seen}
          {:ok, _other} -> {:halt, {:duplicate, index}}
          :error -> {:cont, Map.put(seen, key, digest)}
        end
      end)
      |> case do
        {:duplicate, index} -> index
        _seen -> nil
      end
    end
  end

  defp unique_violation?(%Postgrex.Error{postgres: %{code: :unique_violation}}), do: true
  defp unique_violation?(_), do: false

  defp lock(state) do
    key = "#{state.kind}:#{Base.encode16(state.id)}"
    Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [key])
  end

  defp last_position(state) do
    Repo.query!(
      """
      INSERT INTO scopes (kind, scope_id, last_position) VALUES ($1, $2, 0)
      ON CONFLICT (kind, scope_id) DO UPDATE SET kind = EXCLUDED.kind
      RETURNING last_position
      """,
      [to_string(state.kind), state.id]
    ).rows
    |> hd()
    |> hd()
  end

  # Evaluates a submission against the view, creating the view of a new
  # workspace from its creation entry and the account view of its creator.
  defp evaluate(%{kind: :workspace, view: nil} = state, submission, creator) do
    with {:ok, [{ObjectType.authorization_entry(), entry} | rest]} <- decode(submission),
         {:ok, view} <-
           Protocol.workspace_view_create(
             Codec.encode_object({ObjectType.authorization_entry(), entry}),
             [creator]
           ) do
      state = %{state | view: view}

      case rest do
        [] ->
          {:ok, [creation_summary(state)], state}

        _ ->
          case Protocol.workspace_view_apply(view, Codec.encode_submission(rest)) do
            {:ok, admitted} ->
              {:ok, [creation_summary(state) | admitted], state}

            {:error, {reason, index, sequence}} ->
              {:error, rejection(reason, index + 1, sequence), %{state | view: nil}}
          end
      end
    else
      {:ok, _} -> {:error, rejection(:pending, 0, nil), state}
      {:error, {reason, index, sequence}} -> {:error, rejection(reason, index, sequence), state}
      {:error, %{} = rejection} -> {:error, rejection, state}
    end
  end

  defp evaluate(%{kind: :workspace} = state, submission, _creator) do
    result(Protocol.workspace_view_apply(state.view, submission), state)
  end

  defp evaluate(%{kind: :account} = state, submission, _creator) do
    result(Protocol.account_view_apply(state.view, submission), state)
  end

  defp result({:ok, admitted}, state), do: {:ok, admitted, state}

  defp result({:error, {reason, index, sequence}}, state),
    do: {:error, rejection(reason, index, sequence), state}

  defp creation_summary(state) do
    creator =
      state.view
      |> Protocol.workspace_view_state()
      |> Map.fetch!(:members)
      |> Enum.map(&elem(&1, 0))

    %{
      object_type: ObjectType.authorization_entry(),
      resources: [],
      signer_certificate: nil,
      header_sequence: nil,
      recipient_account: nil,
      recipient_guest: nil,
      link: nil,
      existing: false,
      accounts: creator
    }
  end

  defp refresh_accounts(state) do
    for account <- state.accounts do
      with {:ok, account_view} <- Scopes.view(:account, account) do
        Protocol.workspace_view_update_account(state.view, account_view)
      end
    end
  end

  defp insert(state, objects, admitted, last, added, creator) do
    now = DateTime.utc_now()

    rows =
      objects
      |> Enum.zip(admitted)
      |> Enum.with_index(1)
      |> Enum.map(fn {{{type, bytes} = object, summary}, offset} ->
        %{
          scope_kind: to_string(state.kind),
          scope_id: state.id,
          position: last + offset,
          object_type: type,
          bytes: bytes,
          digest: Codec.digest(object),
          stored_at: now,
          resource_ids: summary.resources,
          resource_id: if(summary.header_sequence, do: List.first(summary.resources)),
          signer_certificate: summary.signer_certificate,
          header_sequence: summary.header_sequence,
          recipient_account: summary.recipient_account,
          recipient_guest: summary.recipient_guest,
          link: summary.link,
          account_ids: summary.accounts
        }
      end)

    Repo.insert_all("objects", rows)

    from(s in "scopes",
      where: s.kind == ^to_string(state.kind) and s.scope_id == ^state.id,
      update: [
        set: [last_position: ^(last + length(objects)), creator: coalesce(s.creator, ^creator)],
        inc: [bytes: ^added]
      ]
    )
    |> Repo.update_all([])

    Enum.map(rows, & &1.position)
  end

  ## Views

  defp ensure_view(state) do
    last = current_position(state)
    # A view ahead of the database holds objects that were never stored.
    state =
      if state.view == nil or state.position > last or state.library != library(),
        do: reset(state),
        else: state

    catch_up(state, last)
  end

  defp current_position(state) do
    from(s in "scopes",
      where: s.kind == ^to_string(state.kind) and s.scope_id == ^state.id,
      select: s.last_position
    )
    |> Repo.one()
    |> Kernel.||(0)
  end

  # Applies the stored objects after the view's position, rebuilding the view
  # from the start when it has none.
  defp catch_up(%{position: position} = state, last)
       when position >= last and (state.view != nil or state.kind == :workspace) and last > 0,
       do: {:ok, state}

  defp catch_up(%{kind: :workspace} = state, 0), do: {:ok, state}

  defp catch_up(%{kind: :account} = state, last) do
    state =
      if state.view,
        do: state,
        else: %{state | view: Protocol.account_view_new(state.id), position: 0}

    stored(state, [ObjectType.account_record(), ObjectType.recovery_backup()])
    |> Enum.reduce_while({:ok, state}, fn {position, type, bytes}, {:ok, state} ->
      case Protocol.account_view_apply(state.view, Codec.encode_submission([{type, bytes}])) do
        {:ok, _} -> {:cont, {:ok, %{state | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
    |> finish(last)
  end

  defp catch_up(%{kind: :workspace} = state, last) do
    objects = stored(state, ObjectType.workspace_state_types())

    state =
      if state.view == nil do
        accounts =
          from(o in "objects",
            where: o.scope_kind == "workspace" and o.scope_id == ^state.id,
            select: o.account_ids
          )
          |> Repo.all()
          |> List.flatten()
          |> MapSet.new()

        %{state | accounts: accounts}
      else
        state
      end

    state = subscribe_accounts(state, state.accounts)

    objects
    |> Enum.reduce_while({:ok, state}, fn {position, type, bytes}, {:ok, state} ->
      case apply_stored(state, type, bytes) do
        {:ok, state} -> {:cont, {:ok, %{state | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
    |> finish(last)
  end

  defp finish({:ok, state}, last), do: {:ok, %{state | position: max(state.position, last)}}
  defp finish(error, _last), do: error

  defp apply_stored(%{view: nil} = state, ObjectType.authorization_entry(), bytes) do
    account_views =
      state.accounts
      |> Enum.map(&Scopes.view(:account, &1))
      |> Enum.flat_map(fn
        {:ok, view} -> [view]
        _ -> []
      end)

    case Protocol.workspace_view_create(
           Codec.encode_object({ObjectType.authorization_entry(), bytes}),
           account_views
         ) do
      {:ok, view} -> {:ok, %{state | view: view}}
      error -> error
    end
  end

  defp apply_stored(%{view: nil}, _type, _bytes), do: {:error, :missing_creation}

  defp apply_stored(state, type, bytes) do
    case Protocol.workspace_view_apply(state.view, Codec.encode_submission([{type, bytes}])) do
      {:ok, _} -> {:ok, state}
      error -> error
    end
  end

  defp stored(state, types) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
      where: o.position > ^state.position and o.object_type in ^types,
      order_by: o.position,
      select: {o.position, o.object_type, o.bytes}
    )
    |> Repo.all()
  end

  ## Notifications

  defp subscribe_accounts(state, accounts) do
    new = MapSet.difference(accounts, state.subscribed)
    Enum.each(new, &Phoenix.PubSub.subscribe(Refmd.PubSub, "account_log:" <> &1))
    %{state | subscribed: MapSet.union(state.subscribed, new)}
  end

  defp track_accounts(%{kind: :workspace} = state, admitted) do
    seen =
      admitted
      |> Enum.flat_map(& &1.accounts)
      |> MapSet.new()

    state
    |> subscribe_accounts(seen)
    |> Map.update!(:accounts, &MapSet.union(&1, seen))
  end

  defp track_accounts(state, _admitted), do: state

  # Devices added or removed, and identity keys replaced, after the records
  # that create the account (its first authority record and first device).
  defp notify_security_changes(account, objects) do
    kinds =
      for {ObjectType.account_record(), bytes} <- objects,
          {kind, sequence} <- [Protocol.account_record_kind(bytes)],
          sequence > 1,
          do: kind

    Refmd.Accounts.SecurityNotice.schedule(account, kinds)
  end

  @owner_role <<0::128>>

  defp post_store(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    if Enum.any?(admitted, &(&1.object_type == ObjectType.authorization_entry())) do
      case Protocol.workspace_view_state(view) do
        %{deleted: false, members: members} ->
          owners = for {member, @owner_role, _permissions} <- members, do: member
          Refmd.Sync.Quotas.sync_creator(workspace, owners)

        _ ->
          :ok
      end
    end
  end

  defp post_store(_state, _admitted), do: :ok

  defp cleanup_if_deleted(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    if Enum.any?(admitted, &(&1.object_type == ObjectType.authorization_entry())) and
         Protocol.workspace_view_state(view).deleted do
      Refmd.Sync.Retention.cleanup_deleted_workspace(workspace)
    end
  end

  defp cleanup_if_deleted(_state, _admitted), do: :ok

  defp broadcast(state, positions, objects, admitted) do
    stored_at = System.system_time(:millisecond)

    entries =
      [positions, objects, admitted]
      |> Enum.zip()
      |> Enum.map(fn {position, {type, bytes}, summary} ->
        %{position: position, stored_at: stored_at, type: type, bytes: bytes, summary: summary}
      end)

    Phoenix.PubSub.broadcast(Refmd.PubSub, Scopes.topic(state.kind, state.id), {:stored, entries})

    if state.kind == :workspace do
      auth_entries = Enum.filter(admitted, &(&1.object_type == ObjectType.authorization_entry()))

      if auth_entries != [] do
        affected =
          case state.view && Protocol.workspace_view_state(state.view) do
            %{deleted: true, members: members} ->
              Enum.map(members, &elem(&1, 0))

            _ ->
              Enum.flat_map(auth_entries, & &1.accounts)
          end

        affected
        |> Enum.uniq()
        |> Refmd.Sync.Memberships.changed()
      end
    end

    if state.kind == :account do
      notify_security_changes(state.id, objects)
    end

    if state.kind == :account and
         Enum.any?(objects, fn {type, _} -> type == ObjectType.account_record() end) do
      Phoenix.PubSub.broadcast(
        Refmd.PubSub,
        "account_log:" <> state.id,
        {:account_updated, state.id}
      )
    end
  end

  defp rejection(reason, index, sequence) do
    %{reason: reason, index: index, sequence: sequence}
  end
end
