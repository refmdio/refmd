package refmd

import "encoding/json"

// DocumentSummary is a document summary returned by `documents.list`.
type DocumentSummary struct {
	Document  string  `json:"document"`
	Workspace string  `json:"workspace"`
	Title     string  `json:"title"`
	Path      string  `json:"path,omitempty"`
	Type      string  `json:"type,omitempty"`
	Parent    *string `json:"parent,omitempty"`
}

// FolderSummary is a folder summary returned by `folders.list`.
type FolderSummary struct {
	Folder    string  `json:"folder"`
	Workspace string  `json:"workspace"`
	Title     string  `json:"title,omitempty"`
	Path      string  `json:"path,omitempty"`
	Parent    *string `json:"parent,omitempty"`
}

// DocumentFilter filters results for `documents.query`.
type DocumentFilter struct {
	Folder      string         `json:"folder,omitempty"`
	Tag         string         `json:"tag,omitempty"`
	Type        string         `json:"type,omitempty"`
	FrontMatter map[string]any `json:"front_matter,omitempty"`
}

// DocumentQuery holds parameters for `documents.query`.
type DocumentQuery struct {
	Workspace string          `json:"workspace,omitempty"`
	Fields    []string        `json:"fields,omitempty"`
	Filter    *DocumentFilter `json:"filter,omitempty"`
}

// DocumentMetadata is a document metadata entry returned by `documents.query`.
type DocumentMetadata struct {
	Document    string   `json:"document"`
	Workspace   string   `json:"workspace"`
	Title       string   `json:"title"`
	Type        string   `json:"type,omitempty"`
	Parent      *string  `json:"parent,omitempty"`
	Path        string   `json:"path,omitempty"`
	Tags        []string `json:"tags,omitempty"`
	FrontMatter any      `json:"front_matter,omitempty"`
	Headings    []any    `json:"headings,omitempty"`
	Links       []any    `json:"links,omitempty"`
	Embeds      []any    `json:"embeds,omitempty"`
	BlockIDs    []any    `json:"block_ids,omitempty"`
	Tasks       []any    `json:"tasks,omitempty"`
	Created     *uint64  `json:"created,omitempty"`
	Modified    *uint64  `json:"modified,omitempty"`
	Length      *int     `json:"length,omitempty"`
}

// SearchQuery holds parameters for `search`.
type SearchQuery struct {
	Query     string `json:"query"`
	Workspace string `json:"workspace,omitempty"`
	Limit     int    `json:"limit,omitempty"`
}

// SearchHit is one search match returned by `search`.
type SearchHit struct {
	Document  string `json:"document"`
	Workspace string `json:"workspace"`
	Title     string `json:"title"`
	Path      string `json:"path,omitempty"`
	Excerpt   string `json:"excerpt,omitempty"`
}

// OutgoingLink is one resolved or unresolved link returned by `links.outgoing`.
type OutgoingLink struct {
	Document *string `json:"document"`
	Title    *string `json:"title"`
	Path     *string `json:"path"`
	Text     string  `json:"text"`
}

// DocumentRevision is one historical revision returned by `history.list`.
type DocumentRevision struct {
	Version string  `json:"version"`
	At      uint64  `json:"at"`
	Mine    bool    `json:"mine"`
	Author  *string `json:"author"`
}

// DocumentSnapshot is a reconstructed revision returned by `history.get`.
type DocumentSnapshot struct {
	Document string  `json:"document"`
	Version  string  `json:"version"`
	At       uint64  `json:"at"`
	Mine     bool    `json:"mine"`
	Author   *string `json:"author"`
	Text     string  `json:"text"`
}

// CommentEntry is one comment inside a CommentThread returned by `comments.list`.
type CommentEntry struct {
	Comment string  `json:"comment"`
	Author  *string `json:"author"`
	Mine    bool    `json:"mine"`
	Text    string  `json:"text"`
	Created uint64  `json:"created"`
	Edited  *uint64 `json:"edited"`
	Deleted bool    `json:"deleted"`
}

// CommentThread is one comment thread returned by `comments.list`.
type CommentThread struct {
	Thread   string          `json:"thread"`
	Resolved bool            `json:"resolved"`
	Range    *SelectionRange `json:"range"`
	Comments []CommentEntry  `json:"comments"`
}

// CreateComment holds parameters for `comments.create`.
type CreateComment struct {
	Document string          `json:"document"`
	Text     string          `json:"text"`
	Thread   *string         `json:"thread,omitempty"`
	Range    *SelectionRange `json:"range,omitempty"`
}

// CreatedComment is returned by `comments.create`.
type CreatedComment struct {
	Thread  string `json:"thread"`
	Comment string `json:"comment"`
}

// ResolvedCommentThread is returned by `comments.resolve`.
type ResolvedCommentThread struct {
	Thread   string `json:"thread"`
	Resolved bool   `json:"resolved"`
}

// Document is the full document returned by `document.get`.
type Document struct {
	Document  string `json:"document"`
	Workspace string `json:"workspace"`
	Title     string `json:"title"`
	Type      string `json:"type,omitempty"`
	Text      string `json:"text"`
}

// CreateDocument holds parameters for `document.create`.
type CreateDocument struct {
	Workspace string  `json:"workspace"`
	Title     string  `json:"title"`
	Type      string  `json:"type,omitempty"`
	Parent    *string `json:"parent,omitempty"`
	Text      *string `json:"text,omitempty"`
}

// CreatedDocument is returned by `document.create`.
type CreatedDocument struct {
	Document string `json:"document"`
}

// EditDocument holds parameters for `document.edit`.
type EditDocument struct {
	Document string  `json:"document"`
	Text     *string `json:"text,omitempty"`
	Start    *int    `json:"start,omitempty"`
	End      *int    `json:"end,omitempty"`
	Insert   *string `json:"insert,omitempty"`
}

// CreatedFolder is returned by `folder.create`.
type CreatedFolder struct {
	Folder string `json:"folder"`
}

// AttachmentInfo is metadata returned by `attachments.list`.
type AttachmentInfo struct {
	Attachment string  `json:"attachment"`
	Name       string  `json:"name"`
	Type       string  `json:"type,omitempty"`
	Size       *uint64 `json:"size,omitempty"`
}

// AttachmentContent is returned by `attachment.get` (base64 content).
type AttachmentContent struct {
	Name    string `json:"name,omitempty"`
	Type    string `json:"type,omitempty"`
	Content string `json:"content"`
}

// CreateAttachment holds parameters for `attachment.create` (base64 content).
type CreateAttachment struct {
	Document string `json:"document"`
	Name     string `json:"name"`
	Type     string `json:"type"`
	Content  string `json:"content"`
}

// CreatedAttachment is returned by `attachment.create`.
type CreatedAttachment struct {
	Attachment string `json:"attachment"`
	Link       string `json:"link"`
}

// DataPlace identifies where plugin key-value data is stored.
type DataPlace struct {
	Workspace    string `json:"workspace,omitempty"`
	Document     string `json:"document,omitempty"`
	TypeDocument string `json:"type_document,omitempty"`
}

// FetchRequest holds parameters for `network.fetch`.
type FetchRequest struct {
	URL     string            `json:"url"`
	Method  string            `json:"method,omitempty"`
	Headers map[string]string `json:"headers,omitempty"`
	Body    *string           `json:"body,omitempty"`
}

// FetchResponse is returned by `network.fetch`.
type FetchResponse struct {
	Status  int     `json:"status"`
	Headers any     `json:"headers,omitempty"`
	Body    *string `json:"body,omitempty"`
}

// StreamRequest holds parameters for `network.stream`.
type StreamRequest struct {
	URL      string            `json:"url"`
	Method   string            `json:"method,omitempty"`
	Headers  map[string]string `json:"headers,omitempty"`
	Body     *string           `json:"body,omitempty"`
	Format   string            `json:"format,omitempty"`
	Instance *string           `json:"instance,omitempty"`
}

// StartedStream is returned by `network.stream`.
type StartedStream struct {
	Stream string `json:"stream"`
}

// SelectionRange is a UTF-8 byte range inside a document.
type SelectionRange struct {
	Start int `json:"start"`
	End   int `json:"end"`
}

// OpenPosition specifies a position inside a document for `workspace.open`.
type OpenPosition struct {
	Offset  *int            `json:"offset,omitempty"`
	Line    *int            `json:"line,omitempty"`
	Heading string          `json:"heading,omitempty"`
	Select  *SelectionRange `json:"select,omitempty"`
}

// OpenTarget holds parameters for `workspace.open`.
type OpenTarget struct {
	Document string        `json:"document,omitempty"`
	View     string        `json:"view,omitempty"`
	Place    string        `json:"place,omitempty"`
	Position *OpenPosition `json:"position,omitempty"`
}

// OpenTab is one open tab returned by `workspace.tabs`.
type OpenTab struct {
	Pane     string  `json:"pane"`
	Document *string `json:"document,omitempty"`
	View     *string `json:"view,omitempty"`
	Title    string  `json:"title"`
	Active   bool    `json:"active"`
}

// ClientCommand is one client command returned by `commands.list`.
type ClientCommand struct {
	Command string `json:"command"`
	Title   string `json:"title"`
}

func callTyped[T any](method string, params any) (T, error) {
	var zero T
	if params == nil {
		params = map[string]any{}
	}
	payload, err := json.Marshal(map[string]any{
		"method": method,
		"params": params,
	})
	if err != nil {
		return zero, err
	}
	rawReply := invokeHost(payload)
	var envelope struct {
		Result json.RawMessage `json:"result"`
		Error  *Error          `json:"error"`
	}
	if err := json.Unmarshal(rawReply, &envelope); err != nil {
		return zero, NewError("failed", err.Error())
	}
	if envelope.Error != nil {
		return zero, envelope.Error
	}
	if len(envelope.Result) == 0 || string(envelope.Result) == "null" {
		return zero, nil
	}
	var out T
	if err := json.Unmarshal(envelope.Result, &out); err != nil {
		return zero, NewError("failed", err.Error())
	}
	return out, nil
}

// Time

func TimeNow() (uint64, error) {
	return callTyped[uint64]("time.now", nil)
}

func TimeOffset() (int64, error) {
	return callTyped[int64]("time.offset", nil)
}

// Documents

func DocumentsList(workspace string) ([]DocumentSummary, error) {
	params := map[string]any{}
	if workspace != "" {
		params["workspace"] = workspace
	}
	return callTyped[[]DocumentSummary]("documents.list", params)
}

func DocumentsQuery(query DocumentQuery) ([]DocumentMetadata, error) {
	return callTyped[[]DocumentMetadata]("documents.query", query)
}

func DocumentGet(document string) (Document, error) {
	return callTyped[Document]("document.get", map[string]any{"document": document})
}

func DocumentCreate(req CreateDocument) (CreatedDocument, error) {
	return callTyped[CreatedDocument]("document.create", req)
}

func DocumentEdit(req EditDocument) error {
	_, err := Call("document.edit", req)
	return err
}

func DocumentRename(document, title string) error {
	_, err := Call("document.rename", map[string]any{"document": document, "title": title})
	return err
}

func DocumentMove(document string, parent *string) error {
	_, err := Call("document.move", map[string]any{"document": document, "parent": parent})
	return err
}

func DocumentDelete(document string) error {
	_, err := Call("document.delete", map[string]any{"document": document})
	return err
}

func Search(query SearchQuery) ([]SearchHit, error) {
	return callTyped[[]SearchHit]("search", query)
}

func LinksOutgoing(document string) ([]OutgoingLink, error) {
	return callTyped[[]OutgoingLink]("links.outgoing", map[string]any{"document": document})
}

func LinksBacklinks(document string) ([]DocumentSummary, error) {
	return callTyped[[]DocumentSummary]("links.backlinks", map[string]any{"document": document})
}

func HistoryList(document string, limit *int) ([]DocumentRevision, error) {
	params := map[string]any{"document": document}
	if limit != nil {
		params["limit"] = *limit
	}
	return callTyped[[]DocumentRevision]("history.list", params)
}

func HistoryGet(document, version string) (DocumentSnapshot, error) {
	return callTyped[DocumentSnapshot]("history.get", map[string]any{
		"document": document,
		"version":  version,
	})
}

// Comments

func CommentsList(document string) ([]CommentThread, error) {
	return callTyped[[]CommentThread]("comments.list", map[string]any{"document": document})
}

func CommentsCreate(req CreateComment) (CreatedComment, error) {
	return callTyped[CreatedComment]("comments.create", req)
}

func CommentsResolve(document, thread string, resolved bool) (ResolvedCommentThread, error) {
	return callTyped[ResolvedCommentThread]("comments.resolve", map[string]any{
		"document": document,
		"thread":   thread,
		"resolved": resolved,
	})
}

// Folders

func FoldersList(workspace string) ([]FolderSummary, error) {
	params := map[string]any{}
	if workspace != "" {
		params["workspace"] = workspace
	}
	return callTyped[[]FolderSummary]("folders.list", params)
}

func FolderCreate(workspace, title string, parent *string) (CreatedFolder, error) {
	return callTyped[CreatedFolder]("folder.create", map[string]any{
		"workspace": workspace,
		"title":     title,
		"parent":    parent,
	})
}

func FolderRename(folder, title string) error {
	_, err := Call("folder.rename", map[string]any{"folder": folder, "title": title})
	return err
}

func FolderMove(folder string, parent *string) error {
	_, err := Call("folder.move", map[string]any{"folder": folder, "parent": parent})
	return err
}

func FolderDelete(folder string) error {
	_, err := Call("folder.delete", map[string]any{"folder": folder})
	return err
}

// Attachments

func AttachmentsList(document string) ([]AttachmentInfo, error) {
	return callTyped[[]AttachmentInfo]("attachments.list", map[string]any{"document": document})
}

func AttachmentGet(attachment string) (AttachmentContent, error) {
	return callTyped[AttachmentContent]("attachment.get", map[string]any{"attachment": attachment})
}

func AttachmentCreate(req CreateAttachment) (CreatedAttachment, error) {
	return callTyped[CreatedAttachment]("attachment.create", req)
}

func AttachmentDelete(attachment string) (bool, error) {
	res, err := callTyped[struct {
		Deleted bool `json:"deleted"`
	}]("attachment.delete", map[string]any{"attachment": attachment})
	return res.Deleted, err
}

// Data & Credentials

func DataGet(place DataPlace) (any, error) {
	return Call("data.get", map[string]any{"place": place})
}

func DataSet(place DataPlace, value any) error {
	_, err := Call("data.set", map[string]any{"place": place, "value": value})
	return err
}

func DataPatch(place DataPlace, ops []map[string]any) error {
	_, err := Call("data.patch", map[string]any{"place": place, "ops": ops})
	return err
}

func CredentialGet(name string) (*string, error) {
	return callTyped[*string]("credentials.get", map[string]any{"name": name})
}

func CredentialSet(name string, value *string) error {
	_, err := Call("credentials.set", map[string]any{"name": name, "value": value})
	return err
}

// Network

func Fetch(req FetchRequest) (FetchResponse, error) {
	return callTyped[FetchResponse]("network.fetch", req)
}

func NetworkStream(req StreamRequest) (StartedStream, error) {
	return callTyped[StartedStream]("network.stream", req)
}

func NetworkCancel(stream string) error {
	_, err := Call("network.cancel", map[string]any{"stream": stream})
	return err
}

// Settings

func SettingsGet() (any, error) {
	return Call("settings.get", nil)
}

func SettingsSet(value any) error {
	_, err := Call("settings.set", map[string]any{"value": value})
	return err
}

// Workspace & Commands

func WorkspaceOpen(target OpenTarget) error {
	_, err := Call("workspace.open", target)
	return err
}

func WorkspaceTabs() ([]OpenTab, error) {
	return callTyped[[]OpenTab]("workspace.tabs", nil)
}

func CommandsList() ([]ClientCommand, error) {
	return callTyped[[]ClientCommand]("commands.list", nil)
}

func CommandsRun(command string) error {
	_, err := Call("commands.run", map[string]any{"command": command})
	return err
}

// UI & Progress

func ViewUpdate(instance string, updates []any) error {
	_, err := Call("view.update", map[string]any{"instance": instance, "updates": updates})
	return err
}

func ViewTimer(instance, id string, delayMs *uint64, repeat bool) error {
	_, err := Call("view.timer", map[string]any{
		"instance": instance,
		"id":       id,
		"delay_ms": delayMs,
		"repeat":   repeat,
	})
	return err
}

func ViewPresence(instance string, state any) error {
	_, err := Call("view.presence", map[string]any{
		"instance": instance,
		"state":    state,
	})
	return err
}

func ProgressSet(label string, current, total *uint64) error {
	_, err := Call("progress.set", map[string]any{
		"label":   label,
		"current": current,
		"total":   total,
	})
	return err
}

func ProgressClear() error {
	return ProgressSet("", nil, nil)
}
