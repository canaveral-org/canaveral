// The service behind the HTTPS end-to-end test: one static program.
package main

import (
	"bufio"
	"crypto/rand"
	"crypto/sha1"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"io"
	"net/http"
	"strconv"
	"time"
)

func main() {
	id := make([]byte, 8)
	_, _ = rand.Read(id)
	name := hex.EncodeToString(id)
	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{
			"replica": name, "host": r.Host, "path": r.URL.RequestURI(),
			"for": r.Header.Values("X-Forwarded-For"), "proto": r.Header.Values("X-Forwarded-Proto"),
		})
	})
	// Ask another service of the same project by its name.
	other := http.Client{Timeout: time.Second, Transport: &http.Transport{DisableKeepAlives: true}}
	http.HandleFunc("/api", func(w http.ResponseWriter, _ *http.Request) {
		var answer struct {
			Replica string `json:"replica"`
		}
		response, err := other.Get("http://api:8080/")
		if err == nil {
			err = json.NewDecoder(response.Body).Decode(&answer)
			_ = response.Body.Close()
		}
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"replica": name, "api": answer.Replica})
	})
	http.HandleFunc("/upload", func(w http.ResponseWriter, r *http.Request) {
		hash := sha256.New()
		size, err := io.Copy(hash, r.Body)
		if err != nil {
			http.Error(w, "incomplete", http.StatusBadRequest)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"size": size, "sha256": hex.EncodeToString(hash.Sum(nil))})
	})
	http.HandleFunc("/download", func(w http.ResponseWriter, r *http.Request) {
		size, _ := strconv.Atoi(r.URL.Query().Get("bytes"))
		block := make([]byte, 251*256)
		for i := range block {
			block[i] = byte(i % 251)
		}
		w.Header().Set("Content-Length", strconv.Itoa(size))
		for size > 0 {
			part := block[:min(size, len(block))]
			if _, err := w.Write(part); err != nil {
				return
			}
			size -= len(part)
		}
	})
	http.HandleFunc("/ws", echo)
	server := http.Server{Addr: ":8080", ReadHeaderTimeout: 10 * time.Second}
	panic(server.ListenAndServe())
}

// echo returns every short frame of a WebSocket client.
func echo(w http.ResponseWriter, r *http.Request) {
	socket, buffered, err := http.NewResponseController(w).Hijack()
	if err != nil {
		return
	}
	defer socket.Close()
	accept := sha1.Sum([]byte(r.Header.Get("Sec-WebSocket-Key") + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))
	_, _ = io.WriteString(socket, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: "+
		base64.StdEncoding.EncodeToString(accept[:])+"\r\n\r\n")
	for {
		frame, err := readFrame(buffered.Reader)
		if err != nil {
			return
		}
		if _, err := socket.Write(append([]byte{0x81, byte(len(frame))}, frame...)); err != nil {
			return
		}
	}
}

func readFrame(in *bufio.Reader) ([]byte, error) {
	head := make([]byte, 6)
	if _, err := io.ReadFull(in, head); err != nil {
		return nil, err
	}
	size := int(head[1] & 0x7f)
	if head[0] != 0x81 || head[1]&0x80 == 0 || size > 125 {
		return nil, io.ErrUnexpectedEOF
	}
	frame := make([]byte, size)
	if _, err := io.ReadFull(in, frame); err != nil {
		return nil, err
	}
	for i := range frame {
		frame[i] ^= head[2+i%4]
	}
	return frame, nil
}
