defmodule RefmdWeb.CoreComponents do
  @moduledoc """
  The components of the server's own pages: sign-in, login codes, consent, and
  errors. The pages run no scripts and are styled by `priv/static/css/pages.css`.
  """

  use Phoenix.Component
  use Gettext, backend: RefmdWeb.Gettext

  @doc "Renders the flash message of one kind."
  attr :flash, :map, default: %{}
  attr :kind, :atom, values: [:info, :error]

  def flash(assigns) do
    ~H"""
    <div
      :if={message = Phoenix.Flash.get(@flash, @kind)}
      role={if @kind == :error, do: "alert", else: "status"}
      class={["alert", @kind == :error && "error"]}
    >
      <p>{message}</p>
    </div>
    """
  end

  @doc """
  Renders a button, or a link styled as one when `href` is given: `primary`
  for the page's one main action, `outline` (the default) for others, and
  `ghost` for a quiet alternative.
  """
  attr :rest, :global, include: ~w(href name value disabled type formaction formnovalidate)
  attr :variant, :string, default: "outline", values: ~w(primary outline ghost)
  slot :inner_block, required: true

  def button(assigns) do
    ~H"""
    <a :if={@rest[:href]} class={["button", @variant]} {@rest}>
      {render_slot(@inner_block)}
    </a>
    <button :if={!@rest[:href]} class={["button", @variant]} {@rest}>
      {render_slot(@inner_block)}
    </button>
    """
  end

  @doc "Renders a labelled input with its errors."
  attr :id, :any, default: nil
  attr :name, :any, required: true
  attr :label, :string, default: nil
  attr :value, :any, default: nil
  attr :type, :string, default: "text"
  attr :errors, :list, default: []
  attr :hint, :string, default: nil, doc: "help shown under the field and read with it"

  attr :rest, :global,
    include:
      ~w(autocomplete autofocus maxlength minlength pattern placeholder readonly required inputmode aria-describedby)

  def input(assigns) do
    assigns = assign(assigns, :id, assigns.id || assigns.name)

    ~H"""
    <div class="field">
      <label :if={@label} for={@id}>{@label}</label>
      <input
        id={@id}
        name={@name}
        type={@type}
        value={Phoenix.HTML.Form.normalize_value(@type, @value)}
        aria-invalid={@errors != [] && "true"}
        aria-describedby={@hint && "#{@id}-hint"}
        {@rest}
      />
      <p :if={@hint} id={"#{@id}-hint"} class="hint">{@hint}</p>
      <p :for={error <- @errors} class="error">{error}</p>
    </div>
    """
  end

  @doc "Renders a page heading with an optional subtitle."
  slot :inner_block, required: true
  slot :subtitle

  def header(assigns) do
    ~H"""
    <header>
      <h1>{render_slot(@inner_block)}</h1>
      <p :if={@subtitle != []} class="subtitle">{render_slot(@subtitle)}</p>
    </header>
    """
  end

  @doc "Translates an error message from a changeset."
  def translate_error({msg, opts}) do
    if count = opts[:count] do
      Gettext.dngettext(RefmdWeb.Gettext, "errors", msg, msg, count, opts)
    else
      Gettext.dgettext(RefmdWeb.Gettext, "errors", msg, opts)
    end
  end
end
