defmodule Refmd.Sync.Enrollments do
  @moduledoc """
  Requests to join an account (`docs/sync.md`, section 11.2).

  The server checks that a request's creation time is within five minutes of
  its clock and limits how many requests an account receives. A stored
  request reaches every connected device of the account at once, like any
  object of the account's scope. When a request expires, ten minutes after
  it was stored, the server tells the account's devices, so that its prompts
  close; devices also let requests expire by the time the server stored them,
  so a restart of the server, which forgets the pending expiries, leaves
  nothing open.
  """

  use GenServer

  alias Refmd.Protocol

  @request 3
  # Requests one account receives: enough to try again a few times, few
  # enough that a holder of the user's sign-in cannot flood the user's
  # devices with prompts or try many times.
  @limits [{:timer.minutes(10), 5}, {:timer.hours(24), 20}]

  @doc "The topic on which the server tells an account's devices that a request expired."
  @spec topic(binary()) :: String.t()
  def topic(account), do: "enrollments:" <> Base.encode16(account)

  @doc "How long a request may be answered after it was stored, in milliseconds."
  @spec lifetime_ms() :: pos_integer()
  def lifetime_ms, do: Application.get_env(:refmd, :enrollment_lifetime_ms, :timer.minutes(10))

  @doc """
  Checks the enrollment requests among the decoded `objects` of a submission
  to `account`. Returns `{:ok, hashes}` with the hashes of the requests, or
  `{:error, reason, index}` with the index of the first request refused:
  `:invalid` for a creation time too far from the server's clock, and
  `:rate_limited` when the account received too many requests.
  """
  @spec check(binary(), [{non_neg_integer(), binary()}]) ::
          {:ok, [binary()]} | {:error, :invalid | :rate_limited, non_neg_integer()}
  def check(account, objects) do
    requests =
      objects
      |> Enum.with_index()
      |> Enum.filter(fn {{type, _bytes}, _index} -> type == @request end)

    now = Refmd.Clock.now_ms()

    Enum.reduce_while(requests, {:ok, []}, fn {{_type, bytes}, index}, {:ok, hashes} ->
      case Protocol.enrollment_request_check(bytes, now) do
        {:ok, hash} ->
          if allowed?(account),
            do: {:cont, {:ok, [hash | hashes]}},
            else: {:halt, {:error, :rate_limited, index}}

        {:error, _} ->
          {:halt, {:error, :invalid, index}}
      end
    end)
    |> case do
      {:ok, hashes} -> {:ok, Enum.reverse(hashes)}
      error -> error
    end
  end

  defp allowed?(account) do
    Enum.all?(@limits, fn {scale, limit} ->
      key = "enrollments:#{scale}:" <> Base.encode16(account)
      match?({:allow, _}, Refmd.RateLimit.hit(key, scale, limit))
    end)
  end

  @doc "Schedules telling the account's devices when the stored requests expire."
  @spec stored(binary(), [binary()]) :: :ok
  def stored(_account, []), do: :ok

  def stored(account, hashes) do
    GenServer.cast(__MODULE__, {:stored, account, hashes})
  end

  @doc false
  def start_link(_options), do: GenServer.start_link(__MODULE__, nil, name: __MODULE__)

  @impl true
  def init(nil), do: {:ok, nil}

  @impl true
  def handle_cast({:stored, account, hashes}, state) do
    for hash <- hashes do
      Process.send_after(self(), {:expire, account, hash}, lifetime_ms())
    end

    {:noreply, state}
  end

  @impl true
  def handle_info({:expire, account, hash}, state) do
    Phoenix.PubSub.broadcast(Refmd.PubSub, topic(account), {:enrollment_expired, hash})
    {:noreply, state}
  end
end
