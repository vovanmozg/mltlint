package progress_test

import (
	"bytes"
	"strings"
	"testing"

	"github.com/stretchr/testify/require"
	"github.com/vp/mlt3/internal/progress"
)

// PROG.TTY — on a TTY every Update redraws one line in place via \r, no newline.
func TestProgress_TTY(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, true, "phash")

	p.Update(1234, 71764)
	require.Equal(t, "\rphash: 1234/71764 (1%)", buf.String())

	p.Update(35882, 71764)
	require.Equal(t, "\rphash: 1234/71764 (1%)\rphash: 35882/71764 (50%)", buf.String())
}

// PROG.TTY.FIN — Finish redraws the final state and terminates the line.
func TestProgress_TTY_Finish(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, true, "phash")

	p.Update(100, 200)
	p.Finish(200, 200)
	require.True(t, strings.HasSuffix(buf.String(), "\rphash: 200/200 (100%)\n"))
}

// PROG.TTY.UNK — with unknown total (<= 0) only the count is shown.
func TestProgress_TTY_Unknown(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, true, "scanning")

	p.Update(500, 0)
	require.Equal(t, "\rscanning: 500", buf.String())
}

// PROG.PLAIN — without a TTY, a plain full line is printed only when progress
// crosses the next 10% step; intermediate updates stay silent.
func TestProgress_Plain(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, false, "phash")

	p.Update(50, 1000) // 5% — below first step
	require.Empty(t, buf.String())

	p.Update(101, 1000) // crosses 10%
	require.Equal(t, "phash: 101/1000 (10%)\n", buf.String())

	p.Update(150, 1000) // still within the 10% decade — silent
	require.Equal(t, "phash: 101/1000 (10%)\n", buf.String())

	p.Update(999, 1000) // jumps over several steps at once
	require.Equal(t, "phash: 101/1000 (10%)\nphash: 999/1000 (99%)\n", buf.String())
}

// PROG.PLAIN.UNK — without a TTY and unknown total, a line is printed every
// 10000 files.
func TestProgress_Plain_Unknown(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, false, "scanning")

	p.Update(9999, 0)
	require.Empty(t, buf.String())

	p.Update(10001, 0)
	require.Equal(t, "scanning: 10001\n", buf.String())

	p.Update(15000, 0)
	require.Equal(t, "scanning: 10001\n", buf.String())

	p.Update(20000, 0)
	require.Equal(t, "scanning: 10001\nscanning: 20000\n", buf.String())
}

// PROG.PLAIN.FIN — Finish always prints the final line in plain mode.
func TestProgress_Plain_Finish(t *testing.T) {
	var buf bytes.Buffer
	p := progress.NewPrinter(&buf, false, "phash")

	p.Finish(1000, 1000)
	require.Equal(t, "phash: 1000/1000 (100%)\n", buf.String())
}
