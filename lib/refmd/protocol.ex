defmodule Refmd.Protocol do
  @moduledoc """
  The server's interface to the RefMD protocol core.

  Functions in this module are implemented in Rust by the `refmd_nif` NIF in
  `native/refmd_nif`, which exposes the `refmd-protocol` crate shared with the
  clients. They evaluate encoded submissions (see `docs/sync.md`) against the
  verified state of an account or a workspace.

  A submission is admitted with `{:ok, admitted}`, a list with one map per
  object, or rejected with `{:error, {reason, index, sequence}}`, where
  `reason` is one of `:conflict`, `:duplicate`, `:pending`, `:forbidden`, and
  `:invalid`, `index` is the index of the first rejected object, and
  `sequence` is the current last sequence number for a conflict.
  """

  use Rustler, otp_app: :refmd, crate: "refmd_nif"

  @typedoc "A 16-byte identifier."
  @type id :: <<_::128>>

  @typedoc "A 48-byte hash."
  @type hash :: <<_::384>>

  @type admitted :: %{
          object_type: non_neg_integer(),
          resources: [id()],
          signer_certificate: hash() | nil,
          header_sequence: non_neg_integer() | nil,
          recipient_account: id() | nil,
          recipient_guest: hash() | nil,
          link: id() | nil,
          existing: boolean(),
          accounts: [id()],
          entry_hash: hash() | nil
        }

  @type rejection ::
          {:conflict | :duplicate | :pending | :forbidden | :invalid, non_neg_integer(),
           non_neg_integer() | nil}

  @type result :: {:ok, [admitted()]} | {:error, rejection()}

  @opaque account_view :: reference()
  @opaque workspace_view :: reference()
  @opaque federated_workspace_view :: reference()

  @doc "Creates the view of an account without records."
  @spec account_view_new(id()) :: account_view()
  def account_view_new(_account), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Admits an encoded submission to an account view and applies it."
  @spec account_view_apply(account_view(), binary()) :: result()
  def account_view_apply(_view, _submission), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Creates the view of a workspace from the encoded object of its creation entry
  and the account views of its principals.
  """
  @spec workspace_view_create(binary(), [account_view()]) ::
          {:ok, workspace_view()} | {:error, rejection()}
  def workspace_view_create(_entry, _accounts), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Admits an encoded submission to a workspace view and applies it."
  @spec workspace_view_apply(workspace_view(), binary()) :: result()
  def workspace_view_apply(_view, _submission), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Copies the verified log of an account view into a workspace view."
  @spec workspace_view_update_account(workspace_view(), account_view()) :: boolean()
  def workspace_view_update_account(_view, _account), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The latest authorization state of a workspace view: its sequence number,
  epoch, deletion, pending key replacement, members as
  `{account, role, permission_bits}`, and share links.
  """
  @spec workspace_view_state(workspace_view()) :: map()
  def workspace_view_state(_view), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Reads an encoded attachment manifest and checks it against the encoded
  chunk ciphertexts in order: `{:ok, attachment, resource, chunk_count,
  complete?}`.
  """
  @spec attachment_manifest_check(binary(), [binary()]) ::
          {:ok, id(), id(), non_neg_integer(), boolean()} | {:error, rejection()}
  def attachment_manifest_check(_manifest, _chunks), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The base snapshot of a resource among encoded snapshots, as
  `{index, coverage}` with `coverage` a list of
  `{sender_certificate, last_sequence}`, or `nil`.
  """
  @spec workspace_view_base_snapshot(workspace_view(), id(), [binary()]) ::
          {non_neg_integer(), [{hash(), non_neg_integer()}]} | nil
  def workspace_view_base_snapshot(_view, _resource, _snapshots),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "The coverage of an encoded snapshot, or `nil`."
  @spec snapshot_coverage(binary()) :: [{hash(), non_neg_integer()}] | nil
  def snapshot_coverage(_snapshot), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Evaluates an encoded server request against a workspace view at `now`, in
  milliseconds since the Unix epoch: `{:ok, account, request_hash}` or
  `{:error, reason}`, where `reason` is `:forbidden`, `:expired`,
  `:invalid_signer`, `:pending`, `:invalid`, `:invalid_signature`, `:deleted`,
  `:conflict`, or `:stale_account_state`.
  """
  @spec workspace_view_accept_server_request(workspace_view(), binary(), non_neg_integer()) ::
          {:ok, id(), hash()} | {:error, atom()}
  def workspace_view_accept_server_request(_view, _request, _now),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Checks an encoded enrollment request at `now`, in milliseconds since the
  Unix epoch: its creation time is within five minutes of `now`. Returns
  `{:ok, request_hash}` or `{:error, :invalid}`.
  """
  @spec enrollment_request_check(binary(), non_neg_integer()) ::
          {:ok, hash()} | {:error, :invalid}
  def enrollment_request_check(_request, _now), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Verifies an encoded guest renewal against the encoded certificate of a
  registered guest at `now`, in milliseconds since the Unix epoch:
  `{:ok, renewal_hash}` or `{:error, reason}`, where `reason` is `:invalid`,
  `:expired`, or `:invalid_signature`.
  """
  @spec guest_renewal_check(binary(), binary(), non_neg_integer()) ::
          {:ok, hash()} | {:error, atom()}
  def guest_renewal_check(_renewal, _certificate, _now), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Evaluates an encoded invitation against a workspace view at `now`, in
  milliseconds since the Unix epoch: `{:ok, inviter, role, email}`, with the
  inviting account, the role, and the invited address as the invitation
  carries it, or `{:error, reason}` as for server requests.
  """
  @spec workspace_view_accept_invitation(workspace_view(), binary(), non_neg_integer()) ::
          {:ok, id(), id(), binary()} | {:error, atom()}
  def workspace_view_accept_invitation(_view, _invitation, _now),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "The guest certificate hash of an encoded guest certificate, or `nil`."
  @spec guest_certificate_hash(binary()) :: hash() | nil
  def guest_certificate_hash(_certificate), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The kind and sequence number of an encoded account record, or `nil`.
  """
  @spec account_record_kind(binary()) ::
          {:authority
           | :device_certificate
           | :device_revocation
           | :account_encryption_key
           | :recovery_key
           | :home_server, non_neg_integer()}
          | nil
  def account_record_kind(_record), do: :erlang.nif_error(:nif_not_loaded)

  @doc "The access token hash of a share link's 32-byte access token."
  @spec access_token_hash(<<_::256>>) :: hash()
  def access_token_hash(_token), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The excerpts of the items of an encoded `ResourceKeys` structure that name
  one of `resources`, each as the encoding of a `ResourceKeyExcerpt`.
  """
  @spec resource_key_excerpts(binary(), [id()]) :: [binary()]
  def resource_key_excerpts(_keys, _resources), do: :erlang.nif_error(:nif_not_loaded)

  @doc "The verified home server domain recorded in an account view's log, or `nil`."
  @spec account_view_home_server(account_view()) :: binary() | nil
  def account_view_home_server(_view), do: :erlang.nif_error(:nif_not_loaded)

  @doc "The verified identity fingerprint of an account view's log, or `nil`."
  @spec account_view_fingerprint(account_view()) :: hash() | nil
  def account_view_fingerprint(_view), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Creates a unified federated workspace view from a v1 or v2 creation entry."
  @spec federated_workspace_view_create(binary(), [account_view()]) ::
          {:ok, federated_workspace_view()} | {:error, rejection()}
  def federated_workspace_view_create(_entry, _accounts),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Admits an encoded submission to a federated workspace view and applies it."
  @spec federated_workspace_view_apply(federated_workspace_view(), binary()) :: result()
  def federated_workspace_view_apply(_view, _submission),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Admits an encoded submission to a federated workspace view with temporary extra account logs (rolled back on rejection)."
  @spec federated_workspace_view_apply_with_accounts(
          federated_workspace_view(),
          binary(),
          [account_view()]
        ) :: result()
  def federated_workspace_view_apply_with_accounts(_view, _submission, _extra_accounts),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Updates a principal's verified account log in a federated workspace view."
  @spec federated_workspace_view_update_account(federated_workspace_view(), account_view()) ::
          boolean()
  def federated_workspace_view_update_account(_view, _account),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Returns the resolved state snapshot of a federated workspace view."
  @spec federated_workspace_view_state(federated_workspace_view()) :: map()
  def federated_workspace_view_state(_view), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Returns the distinct homeserver domains participating in a federated workspace."
  @spec federated_workspace_view_participating_servers(federated_workspace_view()) :: [binary()]
  def federated_workspace_view_participating_servers(_view),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Evaluates an encoded `ServerRequest` against a federated workspace view at `now`."
  @spec federated_workspace_view_accept_server_request(
          federated_workspace_view(),
          binary(),
          non_neg_integer()
        ) :: {:ok, id(), hash()} | {:error, atom()}
  def federated_workspace_view_accept_server_request(_view, _request, _now),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Evaluates an encoded email `Invitation` against a federated workspace view at `now`."
  @spec federated_workspace_view_accept_invitation(
          federated_workspace_view(),
          binary(),
          non_neg_integer()
        ) :: {:ok, id(), id(), binary()} | {:error, atom()}
  def federated_workspace_view_accept_invitation(_view, _invitation, _now),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Selects the base snapshot among `{object_type, bytes}` v1/v2 snapshots."
  @spec federated_workspace_view_base_snapshot(
          federated_workspace_view(),
          id(),
          [{non_neg_integer(), binary()}]
        ) :: {non_neg_integer(), [{hash(), non_neg_integer()}]} | nil
  def federated_workspace_view_base_snapshot(_view, _resource, _snapshots),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "The coverage of an encoded v2 `SnapshotV2`, or `nil`."
  @spec snapshot_coverage_v2(binary()) :: [{hash(), non_neg_integer()}] | nil
  def snapshot_coverage_v2(_snapshot), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Checks an encoded v2 `AttachmentManifestV2` against chunk ciphertexts."
  @spec attachment_manifest_v2_check(binary(), [binary()]) ::
          {:ok, id(), id(), non_neg_integer(), boolean()} | {:error, rejection()}
  def attachment_manifest_v2_check(_manifest, _chunks), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Returns up to `limit` DAG entry hashes in topological order missing from `known_heads`."
  @spec federated_workspace_view_missing_entries(
          federated_workspace_view(),
          [hash()],
          non_neg_integer()
        ) :: [hash()]
  def federated_workspace_view_missing_entries(_view, _known_heads, _limit),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Inspects an encoded `AuthorizationEntryV2` without mutating any view."
  @spec authorization_entry_v2_info(binary()) :: {:ok, map()} | {:error, :invalid}
  def authorization_entry_v2_info(_bytes), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Inspects an encoded legacy v1 `AuthorizationEntry` without mutating any view."
  @spec authorization_entry_v1_info(binary()) :: {:ok, map()} | {:error, :invalid}
  def authorization_entry_v1_info(_bytes), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Extracts Merkle excerpts from an encoded v2 `ResourceKeysV2` for `resources`."
  @spec resource_key_excerpts_v2(binary(), [id()]) :: [binary()]
  def resource_key_excerpts_v2(_keys, _resources), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Generates an ML-DSA-87 homeserver signing key pair: `{:ok, seed, public_key}`."
  @spec s2s_generate_signing_key() :: {:ok, binary(), binary()} | {:error, :invalid}
  def s2s_generate_signing_key(), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Computes `Hash(\"refmd.v1.s2s-body-hash\", body)`."
  @spec s2s_body_hash(binary()) :: hash()
  def s2s_body_hash(_body), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Signs an S2S HTTP request with ML-DSA-87."
  @spec s2s_sign_request(
          binary(),
          binary(),
          binary(),
          binary(),
          binary(),
          binary(),
          non_neg_integer(),
          binary(),
          binary()
        ) :: {:ok, binary()} | {:error, :invalid}
  def s2s_sign_request(
        _seed,
        _key_id,
        _origin,
        _destination,
        _method,
        _path_and_query,
        _timestamp,
        _nonce,
        _body
      ),
      do: :erlang.nif_error(:nif_not_loaded)

  @doc "Verifies an S2S HTTP request signature with ML-DSA-87."
  @spec s2s_verify_request(
          binary(),
          binary(),
          binary(),
          binary(),
          binary(),
          binary(),
          non_neg_integer(),
          binary(),
          binary(),
          binary()
        ) :: :ok | {:error, :invalid}
  def s2s_verify_request(
        _public_key,
        _key_id,
        _origin,
        _destination,
        _method,
        _path_and_query,
        _timestamp,
        _nonce,
        _body,
        _signature
      ),
      do: :erlang.nif_error(:nif_not_loaded)

  @doc "Signs a self-signed `ServerKeyDocument` (optionally with TOFU rotation attestations)."
  @spec server_key_document_sign(
          binary(),
          binary(),
          binary(),
          non_neg_integer(),
          [{binary(), binary(), non_neg_integer()}],
          [{binary(), binary()}]
        ) :: {:ok, binary()} | {:error, :invalid}
  def server_key_document_sign(
        _seed,
        _server_name,
        _key_id,
        _valid_until_ts,
        _old_keys,
        _previous_seeds
      ),
      do: :erlang.nif_error(:nif_not_loaded)

  @doc "Verifies a `ServerKeyDocument` against server name, timestamp, and optional pinned key."
  @spec server_key_document_verify(
          binary(),
          binary(),
          non_neg_integer(),
          {binary(), binary()} | nil
        ) :: {:ok, map()} | {:error, :invalid}
  def server_key_document_verify(_doc, _expected_server_name, _now_ts, _pinned),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Validates and canonicalizes a federated handle (`@localpart:server_name`)."
  @spec validate_federated_handle(binary()) ::
          {:ok, binary(), binary()} | {:error, :invalid}
  def validate_federated_handle(_raw), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Validates a canonical server name (`host` or `host:port`)."
  @spec validate_server_name(binary()) :: boolean()
  def validate_server_name(_raw), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Verifies a signed `FederatedInvite` against the inviter's account view."
  @spec federated_invite_verify(binary(), account_view(), non_neg_integer()) ::
          {:ok, map()} | {:error, :invalid}
  def federated_invite_verify(_invite, _inviter_account, _now_ts),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Verifies a signed `FederatedInvite` against both the inviter's account view and workspace authorization state."
  @spec federated_workspace_view_verify_invite(
          federated_workspace_view(),
          binary(),
          account_view(),
          non_neg_integer()
        ) :: {:ok, map()} | {:error, :invalid}
  def federated_workspace_view_verify_invite(_view, _invite, _inviter_account, _now_ts),
    do: :erlang.nif_error(:nif_not_loaded)

  @doc "Extracts account IDs referenced by authorization or key-delivery objects in an encoded `Submission`."
  @spec submission_referenced_accounts(binary()) :: [id()]
  def submission_referenced_accounts(_submission), do: :erlang.nif_error(:nif_not_loaded)
end
