package main_test

import (
	"encoding/json"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/require"
	"golang.org/x/image/draw"
)

// drawing returns a 128x128 image: dark pixels where ink is true, bg elsewhere.
func drawing(bg color.Color, ink func(x, y int) bool) image.Image {
	img := image.NewNRGBA(image.Rect(0, 0, 128, 128))
	for y := 0; y < 128; y++ {
		for x := 0; x < 128; x++ {
			if ink(x, y) {
				img.Set(x, y, color.Black)
			} else {
				img.Set(x, y, bg)
			}
		}
	}
	return img
}

func corner(x, y int) bool { return x < 48 && y < 80 }

func ring(x, y int) bool {
	d := (x-80)*(x-80) + (y-70)*(y-70)
	return d < 40*40 && d > 20*20
}

func writePNG(t *testing.T, path string, img image.Image) {
	t.Helper()
	f, err := os.Create(path)
	require.NoError(t, err)
	defer f.Close()
	require.NoError(t, png.Encode(f, img))
}

// duplicatesOf runs mltlint with the default (exact) threshold on one original
// and one unsorted file and returns the footer's duplicate count.
func duplicatesOf(t *testing.T, writeOrig, writeUnsorted func(dir string)) float64 {
	t.Helper()
	bin := buildBinary(t)
	base := t.TempDir()
	originals := filepath.Join(base, "originals")
	unsorted := filepath.Join(base, "unsorted")
	output := filepath.Join(base, "output")
	for _, d := range []string{originals, unsorted, output} {
		require.NoError(t, os.MkdirAll(d, 0755))
	}
	writeOrig(originals)
	writeUnsorted(unsorted)

	out, err := exec.Command(bin,
		"--originals="+originals, "--unsorted="+unsorted,
		"--dups="+filepath.Join(base, "dups"), "--output="+output,
		"--cache="+filepath.Join(base, "cache.db")).CombinedOutput()
	require.NoError(t, err, "%s", out)

	data, err := os.ReadFile(filepath.Join(output, "mltlint.json"))
	require.NoError(t, err)
	var records []map[string]interface{}
	require.NoError(t, json.Unmarshal(data, &records))
	return records[len(records)-1]["duplicates"].(float64)
}

func pngFile(t *testing.T, name string, img image.Image) func(string) {
	return func(dir string) { writePNG(t, filepath.Join(dir, name), img) }
}

// SCAN.PHASH.ALPHA
func TestE2E_AlphaDifferentDrawings(t *testing.T) {
	n := duplicatesOf(t,
		pngFile(t, "a.png", drawing(color.Transparent, corner)),
		pngFile(t, "b.png", drawing(color.Transparent, ring)))
	require.Equal(t, float64(0), n)
}

// SCAN.PHASH.ALPHA
func TestE2E_AlphaIdenticalDrawings(t *testing.T) {
	n := duplicatesOf(t,
		pngFile(t, "a.png", drawing(color.Transparent, ring)),
		pngFile(t, "b.png", drawing(color.Transparent, ring)))
	require.Equal(t, float64(1), n)
}

// SCAN.PHASH.ALPHA
func TestE2E_AlphaMatchesWhiteBackground(t *testing.T) {
	n := duplicatesOf(t,
		pngFile(t, "a.png", drawing(color.Transparent, ring)),
		pngFile(t, "b.png", drawing(color.White, ring)))
	require.Equal(t, float64(1), n)
}

// E2E.RESIZE
func TestE2E_DownscaledPhoto(t *testing.T) {
	src := filepath.Join(repoRoot(t), "testdata", "media", "10.jpg")
	n := duplicatesOf(t,
		func(dir string) { copyFile(t, src, filepath.Join(dir, "10.jpg")) },
		func(dir string) {
			in, err := os.Open(src)
			require.NoError(t, err)
			defer in.Close()
			img, _, err := image.Decode(in)
			require.NoError(t, err)
			b := img.Bounds()
			small := image.NewRGBA(image.Rect(0, 0, b.Dx()/2, b.Dy()/2))
			draw.CatmullRom.Scale(small, small.Bounds(), img, b, draw.Src, nil)
			out, err := os.Create(filepath.Join(dir, "small.jpg"))
			require.NoError(t, err)
			defer out.Close()
			require.NoError(t, jpeg.Encode(out, small, &jpeg.Options{Quality: 92}))
		})
	require.Equal(t, float64(1), n)
}
