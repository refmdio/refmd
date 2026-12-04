defmodule Refmd.Protocol do
  @moduledoc """
  The server's interface to the RefMD protocol core.

  Functions in this module are implemented in Rust by the `refmd_nif` NIF in
  `native/refmd_nif`, which exposes the `refmd-protocol` crate shared with the
  clients.
  """

  use Rustler, otp_app: :refmd, crate: "refmd_nif"
end
