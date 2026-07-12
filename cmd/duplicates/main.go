package main

import (
	"fmt"
	"os"
	"github.com/vp/mlt3/internal/comparator"
	"github.com/vp/mlt3/internal/scanner"
)

func main() {
	if len(os.Args) < 3 {
		fmt.Fprintln(os.Stderr, "usage: duplicates <originals> <unsorted>")
		os.Exit(2)
	}
	orig, err := scanner.Scan(os.Args[1])
	if err != nil { fmt.Fprintln(os.Stderr, err); os.Exit(1) }
	uns, err := scanner.Scan(os.Args[2])
	if err != nil { fmt.Fprintln(os.Stderr, err); os.Exit(1) }
	for _, m := range comparator.ExactOnly(orig, uns) {
		fmt.Printf("%s => %s\n", m.Unsorted, m.Original)
	}
}
