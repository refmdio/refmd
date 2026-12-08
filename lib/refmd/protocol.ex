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
          existing: boolean()
        }

  @type rejection ::
          {:conflict | :duplicate | :pending | :forbidden | :invalid, non_neg_integer(),
           non_neg_integer() | nil}

  @type result :: {:ok, [admitted()]} | {:error, rejection()}

  @opaque account_view :: reference()
  @opaque workspace_view :: reference()

  @doc "Creates the view of an account without records."
  @spec account_view_new(id()) :: account_view()
  def account_view_new(_account), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Admits an encoded submission to an account view and applies it."
  @spec account_view_apply(account_view(), binary()) :: result()
  def account_view_apply(_view, _submission), do: :erlang.nif_error(:nif_not_loaded)

  @doc "Evaluates an encoded submission against an account view without applying it."
  @spec account_view_evaluate(account_view(), binary()) :: result()
  def account_view_evaluate(_view, _submission), do: :erlang.nif_error(:nif_not_loaded)

  @doc "The sequence number of the account's latest record, or `nil`."
  @spec account_view_sequence(account_view()) :: non_neg_integer() | nil
  def account_view_sequence(_view), do: :erlang.nif_error(:nif_not_loaded)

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

  @doc "Evaluates an encoded submission against a workspace view without applying it."
  @spec workspace_view_evaluate(workspace_view(), binary()) :: result()
  def workspace_view_evaluate(_view, _submission), do: :erlang.nif_error(:nif_not_loaded)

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

  @doc "Renders published Markdown to HTML, omitting raw HTML."
  @spec render_markdown(String.t()) :: String.t()
  def render_markdown(_markdown), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Renders published Markdown to HTML along with its extracted description and
  table of contents (`{html, description, [{level, id, text}]}`).
  """
  @spec render_publication(String.t()) ::
          {String.t(), String.t() | nil, [{pos_integer(), String.t(), String.t()}]}
  def render_publication(_markdown), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The kind and sequence number of an encoded account record, or `nil`.
  """
  @spec account_record_kind(binary()) ::
          {:authority
           | :device_certificate
           | :device_revocation
           | :account_encryption_key
           | :recovery_key, non_neg_integer()}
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

  @doc "Every object type as `{value, account_scope?}`."
  @spec object_types() :: [{non_neg_integer(), boolean()}]
  def object_types, do: :erlang.nif_error(:nif_not_loaded)
end
