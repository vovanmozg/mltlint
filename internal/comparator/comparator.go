package comparator

import "github.com/vp/mlt3/internal/scanner"

type Match struct{ Original, Unsorted string }

func ExactOnly(originals, unsorted []scanner.File) []Match {
	by := map[string]string{}
	for _, f := range originals {
		by[f.MD5] = f.Path
	}
	var m []Match
	for _, f := range unsorted {
		if o, ok := by[f.MD5]; ok {
			m = append(m, Match{Original: o, Unsorted: f.Path})
		}
	}
	return m
}
