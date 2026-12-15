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
  alias Refmd.Sync.{Codec, Events, ObjectType}

  require ObjectType

  @registry Refmd.Sync.Registry
  @supervisor Refmd.Sync.ScopeSupervisor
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
    GenServer.start_link(__MODULE__, {kind, id}, name: Events.scope_via(kind, id))
  end

  @doc """
  Submits an encoded `Submission` to a scope on behalf of `principal`, the
  account of the connection.
  """
  @spec submit(:account | :workspace, binary(), binary(), binary() | nil) ::
          {:ok, [non_neg_integer()]} | {:error, map()}
  def submit(kind, id, submission, principal) do
    call(kind, id, {:submit, submission, principal, nil, []})
  end

  @doc """
  Submits an encoded `Submission` received over S2S federation from
  `origin_server`. Skips immediate local attachment chunk presence checks
  (chunks are fetched on demand from peers) and tags stored objects with
  `origin_server` to avoid echo fan-out.
  """
  @spec submit_federated(
          :account | :workspace,
          binary(),
          binary(),
          binary() | nil,
          String.t() | nil,
          keyword()
        ) ::
          {:ok, [non_neg_integer()]} | {:error, map()}
  def submit_federated(kind, id, submission, principal, origin_server, opts \\ []) do
    call(kind, id, {:submit, submission, principal, origin_server, opts})
  end

  @doc "The verified view of a scope."
  def view(kind, id), do: call(kind, id, :view)

  @doc "Stops the scope server for `{kind, id}` if running, dropping its in-memory view."
  def stop(kind, id) do
    case Registry.lookup(@registry, {kind, id}) do
      [{pid, _}] when pid == self() ->
        # Avoid deadlocking by asking the supervisor to terminate ourselves.
        send(pid, :timeout)
        :ok

      [{pid, _}] ->
        DynamicSupervisor.terminate_child(@supervisor, pid)
        :ok

      [] ->
        :ok
    end
  end

  defp call(kind, id, message) do
    pid =
      case DynamicSupervisor.start_child(@supervisor, {__MODULE__, {kind, id}}) do
        {:ok, pid} -> pid
        {:error, {:already_started, pid}} -> pid
      end

    GenServer.call(pid, message, :timer.minutes(1))
  catch
    :exit, {:noproc, _} -> call(kind, id, message)
    :exit, {:normal, _} -> call(kind, id, message)
  end

  @impl true
  def init({kind, id}), do: {:ok, %__MODULE__{kind: kind, id: id}, @idle_timeout}

  @impl true
  def handle_call({:submit, submission, principal, origin_server, opts}, _from, state) do
    {reply, state} = do_submit(state, submission, principal, origin_server, opts)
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
    with {:ok, account_view} <- view(:account, account) do
      Protocol.federated_workspace_view_update_account(view, account_view)
    end

    {:noreply, state, @idle_timeout}
  end

  def handle_info({:account_updated, _}, state), do: {:noreply, state, @idle_timeout}
  def handle_info(:timeout, state), do: {:stop, :normal, state}

  ## Submissions

  defp do_submit(state, submission, principal, origin_server, opts) do
    with {:ok, objects} <- decode(submission),
         :ok <- check_v2_write_gate(state, objects, origin_server),
         :not_found <- existing_positions(state, objects) do
      store(state, submission, objects, principal, origin_server, opts)
    else
      {:existing, positions} -> {{:ok, positions}, state}
      {:error, _} = error -> {error, state}
    end
  end

  defp check_v2_write_gate(%{kind: :workspace}, objects, nil) do
    if Refmd.Federation.Config.v2_writes_enabled?() do
      :ok
    else
      v2_types = ObjectType.v2_workspace_types()

      case Enum.find_index(objects, fn {type, _} -> type in v2_types end) do
        nil -> :ok
        index -> {:error, rejection(:forbidden, index, nil)}
      end
    end
  end

  defp check_v2_write_gate(%{kind: :account}, objects, nil) do
    if Refmd.Federation.Config.v2_writes_enabled?() do
      :ok
    else
      case Enum.find_index(objects, fn {type, _} ->
             type == ObjectType.scoped_keys_delivery_v2()
           end) do
        nil -> :ok
        index -> {:error, rejection(:forbidden, index, nil)}
      end
    end
  end

  defp check_v2_write_gate(_state, _objects, _origin_server), do: :ok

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

  defp store(state, submission, objects, principal, origin_server, opts, attempts \\ 3) do
    # Everything that needs other processes happens before the transaction,
    # which then only checks that no other node stored objects meanwhile.
    with {:ok, state} <- ensure_view(state),
         {:ok, account_views} <- submission_account_views(state, principal, objects, submission),
         :ok <- attachments_present(state, objects, origin_server) do
      case transaction(state, submission, objects, account_views, principal, origin_server) do
        {:ok, {positions, state, admitted}} ->
          state = track_accounts(state, admitted)

          Refmd.Sync.ScopeEffects.after_store(
            state,
            positions,
            objects,
            admitted,
            origin_server,
            opts
          )

          {{:ok, positions}, state}

        {:error, {:quota, state}} ->
          {{:error, rejection(:quota, 0, nil)}, state}

        {:error, {:rejected, %{reason: :pending}, state}}
        when attempts > 1 and state.view != nil ->
          # A principal's account log may have grown since the view was built.
          refresh_accounts(state)
          store(state, submission, objects, principal, origin_server, opts, attempts - 1)

        {:error, {:rejected, rejection, state}} ->
          {{:error, rejection}, state}

        # Another node stored objects meanwhile, possibly this submission.
        {:error, :stale} when attempts > 1 ->
          case existing_positions(state, objects) do
            {:existing, positions} ->
              {{:ok, positions}, state}

            :not_found ->
              store(state, submission, objects, principal, origin_server, opts, attempts - 1)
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

  # An attachment manifest submitted locally is stored only once the server holds
  # the chunks it names (docs/sync.md, section 12). S2S-originated manifests skip
  # this local upload check because chunks are fetched on demand from peers.
  defp attachments_present(%{kind: :workspace, id: workspace}, objects, nil) do
    objects
    |> Enum.with_index()
    |> Enum.find_value(:ok, fn
      {{ObjectType.attachment_manifest(), bytes}, index} ->
        case Refmd.Sync.Attachments.check_manifest(workspace, bytes) do
          :ok -> nil
          :too_large -> {:error, rejection(:too_large, index, nil)}
          :pending -> {:error, rejection(:pending, index, nil)}
        end

      {{ObjectType.attachment_manifest_v2(), bytes}, index} ->
        case Refmd.Sync.Attachments.check_manifest_v2(workspace, bytes) do
          :ok -> nil
          :too_large -> {:error, rejection(:too_large, index, nil)}
          :pending -> {:error, rejection(:pending, index, nil)}
        end

      _ ->
        nil
    end)
  end

  # S2S-originated manifests skip local chunk upload presence checks (chunks are
  # fetched on demand from peers), but still enforce `chunk_count <= max_chunks()`
  # so a peer cannot inject an unbounded manifest that triggers OOM on download.
  defp attachments_present(%{kind: :workspace}, objects, origin_server)
       when is_binary(origin_server) do
    objects
    |> Enum.with_index()
    |> Enum.find_value(:ok, fn
      {{ObjectType.attachment_manifest(), bytes}, index} ->
        if Refmd.Sync.Attachments.check_manifest_bounds(bytes) == :too_large,
          do: {:error, rejection(:too_large, index, nil)}

      {{ObjectType.attachment_manifest_v2(), bytes}, index} ->
        if Refmd.Sync.Attachments.check_manifest_v2_bounds(bytes) == :too_large,
          do: {:error, rejection(:too_large, index, nil)}

      _ ->
        nil
    end)
  end

  defp attachments_present(_state, _objects, _origin_server), do: :ok

  defp mark_attachments(%{kind: :workspace, id: workspace}, objects, positions) do
    for {{type, bytes}, position} <- Enum.zip(objects, positions),
        type in [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()] do
      check =
        if type == ObjectType.attachment_manifest_v2(),
          do: Protocol.attachment_manifest_v2_check(bytes, []),
          else: Protocol.attachment_manifest_check(bytes, [])

      case check do
        {:ok, attachment, _, _, _} ->
          Refmd.Sync.Attachments.mark_referenced(workspace, attachment, position)

        _ ->
          :ok
      end
    end

    :ok
  end

  defp mark_attachments(_state, _objects, _positions), do: :ok

  # Account views needed to evaluate a workspace submission without mutating
  # `state.view` prior to verification:
  # - When `state.view == nil` (workspace creation), returns the creator's
  #   account view plus any existing account scopes referenced by the batch.
  # - When `state.view != nil`, skips the NIF completely unless the batch
  #   contains an authorization or key-delivery object, and loads only existing
  #   account scopes not already tracked in `state.accounts`.
  defp submission_account_views(%{kind: :workspace, view: nil}, nil, objects, submission) do
    views =
      objects
      |> referenced_accounts(submission)
      |> existing_account_scopes()
      |> load_account_views()

    {:ok, views}
  end

  defp submission_account_views(%{kind: :workspace, view: nil}, principal, objects, submission) do
    case view(:account, principal) do
      {:ok, v} when v != nil ->
        extras =
          objects
          |> referenced_accounts(submission)
          |> Enum.reject(&(&1 == principal))
          |> existing_account_scopes()
          |> load_account_views()

        {:ok, [v | extras]}

      error ->
        error
    end
  end

  defp submission_account_views(
         %{kind: :workspace, view: view} = state,
         _principal,
         objects,
         submission
       )
       when view != nil do
    missing =
      objects
      |> referenced_accounts(submission)
      |> Enum.reject(&MapSet.member?(state.accounts, &1))

    if missing == [] do
      {:ok, []}
    else
      {:ok, missing |> existing_account_scopes() |> load_account_views()}
    end
  end

  defp submission_account_views(_state, _principal, _objects, _submission), do: {:ok, []}

  defp referenced_accounts(objects, submission) do
    if Enum.any?(objects, fn {type, _} -> account_referencing_type?(type) end) do
      Protocol.submission_referenced_accounts(submission)
    else
      []
    end
  end

  defp account_referencing_type?(type) do
    type in [
      ObjectType.authorization_entry(),
      ObjectType.workspace_key_delivery(),
      ObjectType.audit_key_delivery(),
      ObjectType.authorization_entry_v2(),
      ObjectType.workspace_key_delivery_v2(),
      ObjectType.audit_key_delivery_v2()
    ]
  end

  defp existing_account_scopes([]), do: []

  defp existing_account_scopes(account_ids) do
    from(s in "scopes",
      where: s.kind == "account" and s.scope_id in ^account_ids and s.last_position > 0,
      select: s.scope_id
    )
    |> Repo.all()
  end

  defp load_account_views(account_ids) do
    Enum.flat_map(account_ids, fn acct ->
      case view(:account, acct) do
        {:ok, v} when v != nil -> [v]
        _ -> []
      end
    end)
  end

  defp transaction(state, submission, objects, creator_views, principal, origin_server) do
    Repo.transaction(fn ->
      lock(state)
      last = last_position(state)
      if last != state.position, do: Repo.rollback(:stale)
      added = Enum.sum(for {_type, bytes} <- objects, do: byte_size(bytes))

      # V2 control-plane objects and S2S-replicated AccountRecords are exempt
      # from storage quota refusal so quota pressure can never cause
      # authorization/key split-brain.
      control_types = ObjectType.control_plane_types()

      quota_bytes =
        Enum.sum(
          for {type, bytes} <- objects,
              type not in control_types and
                not (origin_server != nil and type == ObjectType.account_record()),
              do: byte_size(bytes)
        )

      if quota_bytes > 0 and
           Refmd.Sync.Quotas.check(state.kind, state.id, quota_bytes, principal) != :ok,
         do: Repo.rollback({:quota, state})

      case evaluate(state, submission, creator_views) do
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
              if(state.kind == :workspace, do: principal),
              origin_server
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

  # Evaluates a submission against the unified FederatedWorkspaceView, creating
  # the view of a new workspace from either a v1 (16) or v2 (32) creation entry.
  defp evaluate(%{kind: :workspace, view: nil} = state, submission, creator_views) do
    with {:ok, [{type, entry} | rest]}
         when type in [ObjectType.authorization_entry(), ObjectType.authorization_entry_v2()] <-
           decode(submission),
         {:ok, view} <-
           Protocol.federated_workspace_view_create(
             Codec.encode_object({type, entry}),
             creator_views
           ) do
      state = %{state | view: view}

      entry_hash =
        case Protocol.federated_workspace_view_state(view).heads do
          [h | _] -> h
          _ -> nil
        end

      case rest do
        [] ->
          {:ok, [creation_summary(state, type, entry_hash)], state}

        _ ->
          case Protocol.federated_workspace_view_apply(view, Codec.encode_submission(rest)) do
            {:ok, admitted} ->
              {:ok, [creation_summary(state, type, entry_hash) | admitted], state}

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

  defp evaluate(%{kind: :workspace} = state, submission, []) do
    result(Protocol.federated_workspace_view_apply(state.view, submission), state)
  end

  defp evaluate(%{kind: :workspace} = state, submission, extra_account_views) do
    result(
      Protocol.federated_workspace_view_apply_with_accounts(
        state.view,
        submission,
        extra_account_views
      ),
      state
    )
  end

  defp evaluate(%{kind: :account} = state, submission, _account_views) do
    result(Protocol.account_view_apply(state.view, submission), state)
  end

  defp result({:ok, admitted}, state), do: {:ok, admitted, state}

  defp result({:error, {reason, index, sequence}}, state),
    do: {:error, rejection(reason, index, sequence), state}

  defp creation_summary(state, type, entry_hash) do
    creator =
      state.view
      |> Protocol.federated_workspace_view_state()
      |> Map.fetch!(:members)
      |> Enum.map(&elem(&1, 0))

    %{
      object_type: type,
      resources: [],
      signer_certificate: nil,
      header_sequence: nil,
      recipient_account: nil,
      recipient_guest: nil,
      link: nil,
      existing: false,
      accounts: creator,
      entry_hash: entry_hash
    }
  end

  defp refresh_accounts(%{kind: :workspace, view: view} = state) when view != nil do
    for account <- state.accounts do
      with {:ok, account_view} when account_view != nil <- view(:account, account) do
        Protocol.federated_workspace_view_update_account(view, account_view)
      end
    end
  end

  defp refresh_accounts(_state), do: :ok

  defp insert(state, objects, admitted, last, added, creator, origin_server) do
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
          account_ids: summary.accounts,
          entry_hash: Map.get(summary, :entry_hash),
          origin_server: origin_server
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
        new_accounts =
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^state.id and
                o.position > ^state.position,
            select: o.account_ids
          )
          |> Repo.all()
          |> List.flatten()
          |> MapSet.new()
          |> MapSet.difference(state.accounts)

        if MapSet.size(new_accounts) > 0 do
          for acct <- existing_account_scopes(MapSet.to_list(new_accounts)) do
            with {:ok, account_view} when account_view != nil <- view(:account, acct) do
              Protocol.federated_workspace_view_update_account(state.view, account_view)
            end
          end

          %{state | accounts: MapSet.union(state.accounts, new_accounts)}
        else
          state
        end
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

  defp apply_stored(%{view: nil} = state, type, bytes) do
    account_views =
      state.accounts
      |> Enum.map(&view(:account, &1))
      |> Enum.flat_map(fn
        {:ok, view} -> [view]
        _ -> []
      end)

    case Refmd.Sync.Objects.apply_workspace_object(nil, type, bytes, account_views) do
      {:ok, view} -> {:ok, %{state | view: view}}
      error -> error
    end
  end

  defp apply_stored(state, type, bytes) do
    case Refmd.Sync.Objects.apply_workspace_object(state.view, type, bytes, []) do
      {:ok, view} -> {:ok, %{state | view: view}}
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

    Enum.each(
      new,
      &Phoenix.PubSub.subscribe(Refmd.PubSub, Events.account_log_topic(&1))
    )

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

  defp rejection(reason, index, sequence) do
    %{reason: reason, index: index, sequence: sequence}
  end
end
