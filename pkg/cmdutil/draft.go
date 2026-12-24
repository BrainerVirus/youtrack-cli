package cmdutil

import (
	"fmt"
	"os"

	"github.com/BrainerVirus/youtrack-cli/internal/editor"
	"github.com/BrainerVirus/youtrack-cli/internal/iostreams"
)

// Draft is text the user wrote, in a file until it is sent, so that no failure
// or signal loses it. A nil Draft is text not worth a file.
type Draft struct {
	ios          *iostreams.IOStreams
	undone, path string
}

// EditText opens the user's editor on initial and returns what it saved. The
// draft is the editor's own file, or nil when the user wrote nothing new. If
// the editor fails, EditText says where that file is; undone says what did not
// happen, such as "the comment was not posted".
func EditText(f *Factory, undone, initial string) (string, *Draft, error) {
	ios := f.IOStreams
	text, path, err := editor.Edit(editor.Command(), ".md", initial, ios.In, ios.ErrOut)
	var d *Draft
	if path != "" {
		d = &Draft{ios: ios, undone: undone, path: path}
	}
	if err != nil {
		d.Tell()
		return "", nil, err
	}
	return text, d, nil
}

// WriteDraft keeps text, which was typed at a question, in a file whose name
// starts with prefix; nil when it cannot be written.
func WriteDraft(f *Factory, undone, prefix, text string) *Draft {
	file, err := os.CreateTemp("", prefix+"*.md")
	if err != nil {
		return nil
	}
	_, werr := file.WriteString(text)
	if cerr := file.Close(); werr != nil || cerr != nil {
		_ = os.Remove(file.Name())
		return nil
	}
	return &Draft{ios: f.IOStreams, undone: undone, path: file.Name()}
}

// Add adds to the text in the file.
func (d *Draft) Add(text string) {
	file, err := os.OpenFile(d.path, os.O_WRONLY|os.O_APPEND, 0)
	if err != nil {
		return
	}
	_, _ = file.WriteString(text)
	_ = file.Close()
}

// Settle ends the draft with what became of sending it: after an error it says
// where the text is, else it removes the file. Only the first call counts.
func (d *Draft) Settle(err error) {
	if err != nil {
		d.Tell()
	} else if d != nil && d.path != "" {
		_ = os.Remove(d.path)
		d.path = ""
	}
}

// Tell says where the text is and leaves it there.
func (d *Draft) Tell() {
	if d != nil && d.path != "" {
		fmt.Fprintf(d.ios.ErrOut, "! %s; your text is saved in %s\n", d.undone, d.path)
		d.path = ""
	}
}
