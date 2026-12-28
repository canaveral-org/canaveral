// The native fixture compares the scanner with Go's archive reader and writer.
package main

import (
	"archive/tar"
	"fmt"
	"io"
	"os"
	"strings"
	"time"
)

func main() {
	var err error
	if len(os.Args) != 2 {
		err = fmt.Errorf("expected a framing case or write-pax")
	} else {
		switch os.Args[1] {
		case "write-pax":
			err = writePAX()
		case "legacy-directory", "sized-directory":
			err = checkFraming(tar.TypeDir, "d/")
		case "repeated-pax":
			err = checkFraming(tar.TypeReg, "p")
		default:
			err = fmt.Errorf("unknown framing case %q", os.Args[1])
		}
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func checkFraming(kind byte, name string) error {
	reader := tar.NewReader(os.Stdin)
	header, err := reader.Next()
	if err != nil {
		return err
	}
	if header.Typeflag != kind || header.Name != name {
		return fmt.Errorf("first entry was %q of type %q, want %q of type %q",
			header.Name, header.Typeflag, name, kind)
	}
	header, err = reader.Next()
	if err != nil {
		return err
	}
	if header.Typeflag != tar.TypeReg || header.Name != "marker" {
		return fmt.Errorf("expected a separate marker file, got %q of type %q",
			header.Name, header.Typeflag)
	}
	return nil
}

func writePAX() error {
	input, err := os.Stdin.Stat()
	if err != nil {
		return err
	}
	writer := tar.NewWriter(os.Stdout)
	if err := writer.WriteHeader(&tar.Header{Name: "etc/", Typeflag: tar.TypeDir, Mode: 0755, Format: tar.FormatUSTAR}); err != nil {
		return err
	}
	if err := writer.WriteHeader(&tar.Header{Name: "etc/resolv.conf", Typeflag: tar.TypeReg, Mode: 0644, Format: tar.FormatUSTAR}); err != nil {
		return err
	}
	// Set-user-ID root, and cap_net_bind_service with the effective flag, as
	// setcap stores it. The container must run the program without either.
	capability := "\x01\x00\x00\x02\x00\x04\x00\x00" + strings.Repeat("\x00", 12)
	err = writer.WriteHeader(&tar.Header{
		Name:       "hello",
		Typeflag:   tar.TypeReg,
		Mode:       04755,
		PAXRecords: map[string]string{"SCHILY.xattr.security.capability": capability},
		Size:       input.Size(),
		ModTime:    time.Unix(1700000000, 125000000),
		Format:     tar.FormatPAX,
	})
	if err != nil {
		return err
	}
	if _, err := io.Copy(writer, os.Stdin); err != nil {
		return err
	}
	return writer.Close()
}
