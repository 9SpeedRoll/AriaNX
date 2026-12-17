//go:build ignore

// Linux integration driver for /tmp/ice. See docs/NETBIRD_SWITCH.md.
package main

import (
	"bufio"
	"context"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"time"

	ice "github.com/netbirdio/ice/v4"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	if len(os.Args) != 2 || (os.Args[1] != "controlled" && os.Args[1] != "controller") {
		panic("expected controlled or controller")
	}
	a, e := ice.NewAgent(&ice.AgentConfig{NetworkTypes: []ice.NetworkType{ice.NetworkTypeUDP4}, CandidateTypes: []ice.CandidateType{ice.CandidateTypeHost}})
	check(e)
	defer a.Close()
	c := make(chan ice.Candidate, 10)
	check(a.OnCandidate(func(x ice.Candidate) { c <- x }))
	check(a.GatherCandidates())
	remote := (<-c).Marshal()
	u, p, e := a.GetLocalUserCredentials()
	check(e)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	child := exec.CommandContext(ctx, "/tmp/ice", os.Args[1], u+":"+p, remote)
	child.Stderr = os.Stderr
	r, e := child.StdoutPipe()
	check(e)
	check(child.Start())
	s := bufio.NewScanner(r)
	s.Scan()
	creds := strings.Split(s.Text(), ":")
	s.Scan()
	addr, e := ice.UnmarshalCandidate(s.Text())
	check(e)
	check(a.AddRemoteCandidate(addr))
	var con *ice.Conn
	if os.Args[1] == "controlled" {
		con, e = a.Dial(ctx, creds[0], creds[1])
	} else {
		con, e = a.Accept(ctx, creds[0], creds[1])
	}
	check(e)
	for i := 0; i < 5; i++ {
		_, e = con.Write([]byte{4, 0, 0, 0, 99})
		check(e)
		time.Sleep(time.Millisecond * 100)
	}
	check(child.Wait())
	fmt.Println("ICE OK", os.Args[1])
}
