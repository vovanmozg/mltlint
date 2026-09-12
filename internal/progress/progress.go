// Package progress renders phase progress to a terminal or a plain stream.
package progress

import (
	"fmt"
	"io"
)

// plainUnknownStep is how often (in files) a line is printed in plain mode
// when the total is unknown.
const plainUnknownStep = 10000

// Printer renders progress updates for one phase. On a TTY it redraws a
// single line in place with \r; on a plain stream it prints occasional full
// lines so redirected output stays readable. Not safe for concurrent use —
// call Update/Finish from one goroutine.
type Printer struct {
	w     io.Writer
	tty   bool
	label string

	lastDecade int // last printed 10%-step in plain mode
	lastStep   int // last printed count step in plain unknown-total mode
}

// NewPrinter creates a Printer writing to w. tty selects the redraw-in-place
// rendering; label prefixes every line.
func NewPrinter(w io.Writer, tty bool, label string) *Printer {
	return &Printer{w: w, tty: tty, label: label}
}

// Update renders the current state. total <= 0 means the total is unknown and
// only the count is shown.
func (p *Printer) Update(done, total int) {
	if p.tty {
		fmt.Fprintf(p.w, "\r%s", p.line(done, total))
		return
	}

	if total > 0 {
		decade := done * 10 / total // 0..10
		if decade > p.lastDecade {
			p.lastDecade = decade
			fmt.Fprintf(p.w, "%s\n", p.line(done, total))
		}
		return
	}

	step := done / plainUnknownStep
	if step > p.lastStep {
		p.lastStep = step
		fmt.Fprintf(p.w, "%s\n", p.line(done, total))
	}
}

// Finish renders the final state and terminates the line.
func (p *Printer) Finish(done, total int) {
	if p.tty {
		fmt.Fprintf(p.w, "\r%s\n", p.line(done, total))
		return
	}
	fmt.Fprintf(p.w, "%s\n", p.line(done, total))
}

// line formats "label: done/total (pct%)", or "label: done" when the total is
// unknown.
func (p *Printer) line(done, total int) string {
	if total <= 0 {
		return fmt.Sprintf("%s: %d", p.label, done)
	}
	return fmt.Sprintf("%s: %d/%d (%d%%)", p.label, done, total, done*100/total)
}
