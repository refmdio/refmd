defmodule Refmd.Sync.ScopeServer.Storage do
  @moduledoc false

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType, ScopeStore}

  require ObjectType

  def do_submit(state, submission, principal, origin_server, opts, hooks) do
    with {:ok, objects} <- decode(submission),
         :not_found <- ScopeStore.existing_positions(state, objects) do
      store(state, submission, objects, principal, origin_server, opts, hooks)
    else
      {:existing, positions} -> {{:ok, positions}, state}
      {:error, _} = error -> {error, state}
    end
  end

  def store(state, submission, objects, principal, origin_server, opts, hooks, attempts \\ 3) do
    # Everything that needs other processes happens before the transaction,
    # which then only checks that no other node stored objects meanwhile.
    with {:ok, state} <- hooks.ensure_view.(state),
         {:ok, account_views} <-
           submission_account_views(state, principal, objects, submission, hooks.account_view),
         :ok <-
           if(Keyword.get(opts, :attachments_verified, false),
             do: :ok,
             else: ScopeStore.attachments_present(state, objects, origin_server)
           ) do
      case transaction(state, submission, objects, account_views, principal, origin_server, hooks) do
        {:ok, {positions, state, admitted}} ->
          state = hooks.track_accounts.(state, admitted)

          Refmd.Sync.ScopeEffects.after_store(
            state,
            positions,
            objects,
            admitted,
            origin_server,
            opts
          )

          state = hooks.after_commit.(state, objects)

          {{:ok, positions}, state}

        {:error, {:quota, state}} ->
          {{:error, rejection(:quota, 0, nil)}, state}

        {:error, {:rejected, %{reason: :pending}, state}}
        when attempts > 1 and state.view != nil ->
          # A principal's account log may have grown since the view was built.
          hooks.refresh_accounts.(state)
          store(state, submission, objects, principal, origin_server, opts, hooks, attempts - 1)

        {:error, {:rejected, rejection, state}} ->
          {{:error, rejection}, state}

        # Another node stored objects meanwhile, possibly this submission.
        {:error, :stale} when attempts > 1 ->
          case ScopeStore.existing_positions(state, objects) do
            {:existing, positions} ->
              {{:ok, positions}, state}

            :not_found ->
              store(
                state,
                submission,
                objects,
                principal,
                origin_server,
                opts,
                hooks,
                attempts - 1
              )
          end

        {:error, _} ->
          # The view may hold objects that were not stored.
          {{:error, rejection(:pending, 0, nil)}, undo(state, objects, hooks.reset)}
      end
    else
      {:error, %{reason: _} = rejection} -> {{:error, rejection}, state}
      {:error, _} -> {{:error, rejection(:pending, 0, nil)}, hooks.reset.(state)}
    end
  rescue
    error in Postgrex.Error ->
      # A concurrent identical resubmission is answered with its positions.
      existing =
        try do
          unique_violation?(error) and ScopeStore.existing_positions(state, objects)
        rescue
          _ -> false
        end

      case existing do
        {:existing, positions} ->
          {{:ok, positions}, undo(state, objects, hooks.reset)}

        _ ->
          reason = classify_postgrex_error(error)
          {{:error, rejection(reason, 0, nil)}, undo(state, objects, hooks.reset)}
      end

    DBConnection.ConnectionError ->
      {{:error, rejection(:pending, 0, nil)}, undo(state, objects, hooks.reset)}
  end

  def transaction(state, submission, objects, creator_views, principal, origin_server, hooks) do
    Repo.transaction(fn ->
      ScopeStore.lock(state)
      last = ScopeStore.last_position(state)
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
          if index = ScopeStore.duplicate_index(state, objects, admitted),
            do:
              Repo.rollback(
                {:rejected, rejection(:duplicate, index, nil), undo(state, objects, hooks.reset)}
              )

          positions =
            ScopeStore.insert(
              state,
              objects,
              admitted,
              last,
              added,
              if(state.kind == :workspace, do: principal),
              origin_server
            )

          ScopeStore.mark_attachments(state, objects, positions)
          {positions, %{state | position: last + length(objects)}, admitted}

        {:error, rejection, state} ->
          Repo.rollback({:rejected, rejection, state})
      end
    end)
  end

  defp decode(submission) do
    case Codec.decode_submission(submission) do
      {:ok, objects} -> {:ok, objects}
      :too_large -> {:error, rejection(:too_large, 0, nil)}
      :error -> {:error, rejection(:invalid, 0, nil)}
    end
  end

  # Only account records/recovery backups (on `:account` scopes) and
  # authorization entries, resource keys, link keys, guest certificates,
  # trash events, and purge tombstones (on `:workspace` scopes) mutate a server
  # view; a failed submission without them leaves the view intact.
  defp undo(state, objects, reset_fn) do
    view_types = state_view_types(state.kind)

    if Enum.any?(objects, fn {type, _bytes} -> type in view_types end),
      do: reset_fn.(state),
      else: state
  end

  defp state_view_types(:account),
    do: [ObjectType.account_record(), ObjectType.recovery_backup()]

  defp state_view_types(:workspace),
    do: ObjectType.workspace_state_types()

  # Account views needed to evaluate a workspace submission without mutating
  # `state.view` prior to verification:
  # - When `state.view == nil` (workspace creation), returns the creator's
  #   account view plus any existing account scopes referenced by the batch.
  # - When `state.view != nil`, skips the NIF completely unless the batch
  #   contains an authorization or key-delivery object, and loads only existing
  #   account scopes not already tracked in `state.accounts`.
  defp submission_account_views(
         %{kind: :workspace, view: nil},
         nil,
         objects,
         submission,
         account_view_fn
       ) do
    objects
    |> referenced_accounts(submission)
    |> ScopeStore.existing_account_scopes()
    |> load_account_views(account_view_fn)
  end

  defp submission_account_views(
         %{kind: :workspace, view: nil},
         principal,
         objects,
         submission,
         account_view_fn
       ) do
    case account_view_fn.(principal) do
      {:ok, v} when v != nil ->
        extras_res =
          objects
          |> referenced_accounts(submission)
          |> Enum.reject(&(&1 == principal))
          |> ScopeStore.existing_account_scopes()
          |> load_account_views(account_view_fn)

        case extras_res do
          {:ok, extras} -> {:ok, [v | extras]}
          {:error, _} = err -> err
        end

      {:ok, nil} ->
        {:error, :pending_account}

      {:error, _} = error ->
        error
    end
  end

  defp submission_account_views(
         %{kind: :workspace, view: view} = state,
         _principal,
         objects,
         submission,
         account_view_fn
       )
       when view != nil do
    missing =
      objects
      |> referenced_accounts(submission)
      |> Enum.reject(&MapSet.member?(state.accounts, &1))

    if missing == [] do
      {:ok, []}
    else
      missing
      |> ScopeStore.existing_account_scopes()
      |> load_account_views(account_view_fn)
    end
  end

  defp submission_account_views(_state, _principal, _objects, _submission, _account_view_fn),
    do: {:ok, []}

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

  defp load_account_views(account_ids, account_view_fn) do
    Enum.reduce_while(account_ids, {:ok, []}, fn acct, {:ok, acc} ->
      case account_view_fn.(acct) do
        {:ok, v} when v != nil -> {:cont, {:ok, [v | acc]}}
        {:ok, nil} -> {:cont, {:ok, acc}}
        {:error, _} = err -> {:halt, err}
      end
    end)
    |> case do
      {:ok, views} -> {:ok, Enum.reverse(views)}
      {:error, _} = err -> err
    end
  end

  defp unique_violation?(%Postgrex.Error{postgres: %{code: :unique_violation}}), do: true
  defp unique_violation?(_), do: false

  defp classify_postgrex_error(error) do
    cond do
      unique_violation?(error) -> :duplicate
      permanent_data_error?(error) -> :invalid
      true -> :pending
    end
  end

  defp permanent_data_error?(%Postgrex.Error{
         postgres: %{pg_code: <<class::binary-size(2), _::binary>>}
       })
       when class in ["22", "23"],
       do: true

  defp permanent_data_error?(%Postgrex.Error{postgres: %{code: code}})
       when code in [
              :check_violation,
              :foreign_key_violation,
              :not_null_violation,
              :exclusion_violation,
              :data_exception,
              :invalid_text_representation,
              :numeric_value_out_of_range,
              :string_data_right_truncation
            ],
       do: true

  defp permanent_data_error?(_), do: false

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

  defp rejection(reason, index, sequence) do
    %{reason: reason, index: index, sequence: sequence}
  end
end
