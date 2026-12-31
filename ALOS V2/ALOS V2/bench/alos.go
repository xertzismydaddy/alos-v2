package main

import (
	"github.com/guno1928/alos-http/core"
	"log"
	"os"
)

type user struct {
	ID string `json:"id"`
}

func main() {
	cert, key := os.Getenv("AK_CERT"), os.Getenv("AK_KEY")
	if (cert == "") != (key == "") {
		log.Fatal("incomplete TLS settings")
	}
	s := core.New(core.Config{Addr: "127.0.0.1:18191", PlainHTTP: cert == "", HTTPAddr: "-", TLSCertFile: cert, TLSKeyFile: key, Listeners: 4, WorkerCount: 4, MaxRequestsPerIP: 1 << 30, MaxConnsPerIP: 8192, MaxBodySize: 1 << 20, MaxHeaderSize: 16384})
	s.Router.GET("/", func(_ *core.Request, r *core.Response) { r.Status(200).String("Hello, World!") })
	s.Router.GET("/users/:id", func(q *core.Request, r *core.Response) { r.Status(200).JSONMarshal(user{ID: q.ParamValue("id")}) })
	if cert != "" {
		log.Fatal(s.ListenAndServeTLS())
	}
	log.Fatal(s.ListenAndServe())
}
