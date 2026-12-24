package shared

import (
	"fmt"
	"io"
	"os"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// BodyFlags are a comment's --body, --body-file and --editor.
type BodyFlags struct {
	Text   string
	File   string
	Editor bool
}

// Add registers the flags on cmd.
func (b *BodyFlags) Add(cmd *cobra.Command) {
	fl := cmd.Flags()
	fl.StringVarP(&b.Text, "body", "b", "", "Comment `text`")
	fl.StringVarP(&b.File, "body-file", "F", "", "Read the comment from `file` (\"-\" for standard input)")
	fl.BoolVarP(&b.Editor, "editor", "e", false, "Write the comment in your editor")
}

// Check validates the flags after parsing. With none of them, it picks the
// editor when f can prompt and is a usage error otherwise.
func (b *BodyFlags) Check(f *cmdutil.Factory, cmd *cobra.Command) error {
	given := cmd.Flags().Changed("body")
	if err := cmdutil.MutuallyExclusive("specify only one of `--body`, `--body-file` or `--editor`", given, b.File != "", b.Editor); err != nil {
		return err
	}
	if !given && b.File == "" && !b.Editor {
		if !f.IOStreams.CanPrompt() {
			return clierr.FlagErrorf("`--body`, `--body-file` or `--editor` required when not running interactively")
		}
		b.Editor = true
	}
	return nil
}

// Read returns the comment text from the chosen source; the editor starts
// with initial, and its text loses trailing blank space. The draft is what the
// user wrote in the editor; undone says what did not happen if it is not sent.
func (b *BodyFlags) Read(f *cmdutil.Factory, undone, initial string) (string, *cmdutil.Draft, error) {
	ios := f.IOStreams
	switch {
	case b.File == "-":
		data, err := io.ReadAll(ios.In)
		if err != nil {
			return "", nil, fmt.Errorf("reading standard input: %w", err)
		}
		return string(data), nil, nil
	case b.File != "":
		data, err := os.ReadFile(b.File)
		if err != nil {
			return "", nil, fmt.Errorf("reading the comment file: %w", err)
		}
		return string(data), nil, nil
	case b.Editor:
		return cmdutil.EditText(f, undone, initial)
	}
	return b.Text, nil, nil
}
