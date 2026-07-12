package scanner

import (
	"crypto/md5"
	"encoding/hex"
	"io"
	"os"
	"path/filepath"
)

type File struct {
	Path string
	MD5  string
}

func Scan(root string) ([]File, error) {
	var out []File
	err := filepath.Walk(root, func(path string, info os.FileInfo, err error) error {
		if err != nil || info == nil || info.IsDir() {
			return err
		}
		f, err := os.Open(path)
		if err != nil {
			return nil
		}
		defer f.Close()
		h := md5.New()
		if _, err := io.Copy(h, f); err != nil {
			return nil
		}
		out = append(out, File{Path: path, MD5: hex.EncodeToString(h.Sum(nil))})
		return nil
	})
	return out, err
}
