package main

// Run by Bazel (`bazel test //tools/celcheck:celcheck_test`): the model_cel rule writes
// good.cel.json and bad.cel.json from testdata/*.proto, and good_migration.cel.json and
// bad_migration.cel.json from testdata/*.migration.txtpb over good.proto, with the celcheck binary.

import (
	"bytes"
	"encoding/json"
	"os"
	"strings"
	"testing"

	"github.com/google/cel-go/cel"
)

func read(t *testing.T, name string) Report {
	t.Helper()
	b, err := os.ReadFile(name)
	if err != nil {
		t.Fatal(err)
	}
	var r Report
	if err := json.Unmarshal(b, &r); err != nil {
		t.Fatal(err)
	}
	return r
}

func TestAccepted(t *testing.T) {
	r := read(t, "good.cel.json")
	if len(r.Errors) != 0 {
		t.Fatalf("errors: %+v", r.Errors)
	}
	got := map[Site]Checked{}
	for _, c := range r.Checked {
		var b bytes.Buffer
		if err := json.Compact(&b, c.CheckedExpr); err != nil {
			t.Fatal(err)
		}
		c.CheckedExpr = b.Bytes()
		got[c.Site] = c
	}
	want := []Site{
		{"jobs.Job", "conform.message.invariant", 0},
		{"jobs.Job", "conform.message.invariant", 1},
		{"jobs.Job", "buf.validate.message.cel", 0},
		{"jobs.Job", "buf.validate.message.cel_expression", 0},
		{"jobs.Job", "conform.leave_by", 1},
		{"good.proto#0", "conform.channel.leave_by", 0},
		{"good.proto#0", "conform.channel.request", 0},
		{"good.proto#0", "conform.channel.on_leave_by.request", 0},
		{"jobs.Jobs.Assign", "conform.action.guard", 0},
		{"jobs.Jobs.Assign", "conform.action.guard", 1},
		{"jobs.Jobs.Assign", "conform.action.guard", 2},
		{"jobs.Jobs.Assign", "conform.action.guard", 3},
		{"jobs.Jobs.Assign", "conform.action.guard", 4},
		{"jobs.Jobs.Assign", "conform.action.guard", 5},
		{"jobs.Jobs.Assign", "conform.action.guard", 6},
		{"jobs.Jobs.Assign", "conform.action.select", 0},
		{"jobs.Jobs.Assign", "conform.action.select", 1},
		{"jobs.Jobs.Assign", "conform.action.select", 2},
		{"jobs.Jobs.Assign", "conform.action.set", 0},
		{"jobs.Jobs.Assign", "conform.action.set", 1},
		{"jobs.Jobs.Assign", "conform.action.set", 2},
		{"jobs.Jobs.Assign", "conform.action.set", 3},
		{"jobs.Jobs.Assign", "conform.action.set", 4},
		{"jobs.Jobs.Assign", "conform.action.emit", 0},
	}
	if len(got) != len(want) {
		t.Errorf("checked %d expressions, want %d", len(got), len(want))
	}
	for _, s := range want {
		c, ok := got[s]
		if !ok {
			t.Errorf("no CheckedExpr for %+v", s)
			continue
		}
		var ce struct {
			ReferenceMap map[string]json.RawMessage `json:"referenceMap"`
			TypeMap      map[string]json.RawMessage `json:"typeMap"`
			Expr         json.RawMessage            `json:"expr"`
		}
		if err := json.Unmarshal(c.CheckedExpr, &ce); err != nil || len(ce.TypeMap) == 0 || ce.Expr == nil {
			t.Errorf("%+v: not a CheckedExpr: %s", s, c.CheckedExpr)
		}
	}
	for _, id := range []string{`"add_timestamp_duration"`, `"subtract_timestamp_duration"`, `"string_to_duration"`, `"wellKnown":"TIMESTAMP"`} {
		if l := string(got[Site{"jobs.Job", "conform.leave_by", 1}].CheckedExpr); !strings.Contains(l, id) {
			t.Errorf("leave_by lacks %s: %s", id, l)
		}
	}
	if g := string(got[Site{"jobs.Jobs.Assign", "conform.action.set", 2}].CheckedExpr); !strings.Contains(g, `"field":"time"`) {
		t.Errorf("event.time: %s", g)
	}
	if g := string(got[Site{"jobs.Jobs.Assign", "conform.action.guard", 1}].CheckedExpr); !strings.Contains(g, `"name":"jobs.Job.State.QUEUED","value":{"int64Value":"1"}`) {
		t.Errorf("state guard: %s", g)
	}
	if g := string(got[Site{"jobs.Jobs.Assign", "conform.action.guard", 4}].CheckedExpr); !strings.Contains(g, `"add_timestamp_duration"`) || !strings.Contains(g, `"greater_timestamp"`) {
		t.Errorf("time guard: %s", g)
	}
}

func TestRejected(t *testing.T) {
	r := read(t, "bad.cel.json")
	if len(r.Checked) != 0 {
		t.Errorf("accepted %+v", r.Checked)
	}
	type want struct {
		site      Site
		line, col int
		msg       string
	}
	job := func(opt string, i int) Site { return Site{"bad.Job", opt, i} }
	guard := func(i int) Site { return Site{"bad.Bad.Bad", "conform.action.guard", i} }
	sel := func(i int) Site { return Site{"bad.Bad.Bad", "conform.action.select", i} }
	set := func(i int) Site { return Site{"bad.Bad.Bad", "conform.action.set", i} }
	wants := []want{
		{job("conform.message.invariant", 0), 1, 12, "`==` and `!=` compare integers, bools, or a `state` with an enum value"},
		{job("conform.message.invariant", 1), 1, 1, "undeclared reference to 'request'"},
		{job("conform.message.invariant", 2), 1, 12, "`>` is not supported"},
		{job("buf.validate.message.cel", 0), 1, 8, "macros such as all() and exists() are not supported"},
		{job("conform.leave_by", 1), 1, 1, "undeclared reference to 'request'"},
		{job("conform.leave_by", 2), 1, 5, "expression has type int, want google.protobuf.Timestamp"},
		{Site{"bad.proto#0", "conform.channel.leave_by", 0}, 1, 1, "undeclared reference to 'n'"},
		{Site{"bad.proto#0", "conform.channel.request", 0}, 1, 18, "expected type of field 'n' is 'int' but provided type is 'string'"},
		{Site{"bad.proto#0", "conform.channel.on_leave_by.request", 0}, 1, 18, "expected type of field 'n' is 'int' but provided type is 'string'"},
		{guard(0), 1, 10, "`*` is not supported"},
		{guard(1), 1, 11, "or a reference with an id, like `job.owner_id == owner.id`"},
		{guard(2), 1, 14, "`||` and `!` are allowed in invariants"},
		{guard(3), 1, 5, "`size` is not supported"},
		{guard(4), 1, 14, "`state` is compared with a state of bad.Job.State, like `bad.Job.State.QUEUED`"},
		{guard(5), 1, 14, "`?:` is not supported"},
		{guard(6), 1, 4, "has() is not supported"},
		{guard(7), 1, 1, "undeclared reference to 'nope'"},
		{guard(8), 1, 11, "found no matching overload for '_>_' applied to '(int, double)'"},
		{guard(9), 2, 12, "`%` is not supported"},
		{guard(10), 1, 26, "`state` is compared with a state of bad.Job.State"},
		{guard(11), 1, 5, "`==` and `!=` compare integers"},
		{guard(12), 1, 14, "references in a guard must name the same kind of object"},
		{sel(0), 1, 14, "`where` in `select` must be a single reference equality `==`"},
		{sel(1), 1, 14, "references in `select` must name the same kind of object"},
		{set(0), 1, 10, "expression has type bool, want int"},
		{set(1), 1, 4, "expression has type int, want google.protobuf.Timestamp"},
		{set(2), 1, 9, "duration \"1d\" is not a whole number of milliseconds"},
		{Site{"bad.Bad.Bad", "conform.action.emit", 0}, 1, 11, "expected type of field 'n' is 'string' but provided type is 'bool'"},
	}
	if len(r.Errors) != len(wants) {
		t.Errorf("%d errors, want %d: %+v", len(r.Errors), len(wants), r.Errors)
	}
	for i, w := range wants {
		if i >= len(r.Errors) {
			break
		}
		e := r.Errors[i]
		if e.Site != w.site || e.Line != w.line || e.Column != w.col || !strings.Contains(e.Message, w.msg) {
			t.Errorf("error %d: got %+v %d:%d %q, want %+v %d:%d %q", i, e.Site, e.Line, e.Column, e.Message, w.site, w.line, w.col, w.msg)
		}
	}
}

// CEL gives up when an error is followed by too many tokens, and says so without a place.
func TestEveryErrorHasAPlace(t *testing.T) {
	env, err := cel.NewEnv()
	if err != nil {
		t.Fatal(err)
	}
	src := "A{in: 1, " + strings.Repeat("b: 1, ", 300) + "}"
	m := &model{}
	m.compile(env, Site{}, src, cel.BoolType, "", false)
	m.compileLiteral(env, Site{}, src, "")
	if len(m.report.Errors) == 0 {
		t.Fatal("no error")
	}
	for _, e := range m.report.Errors {
		if e.Line < 1 || e.Column < 1 {
			t.Errorf("%d:%d %s", e.Line, e.Column, e.Message)
		}
	}
}

func TestMigration(t *testing.T) {
	r := read(t, "good_migration.cel.json")
	if len(r.Errors) != 0 {
		t.Fatalf("errors: %+v", r.Errors)
	}
	field := func(ty string, i int) Site { return Site{ty, "conform.migration.field", i} }
	want := []Site{field("Job", 0), field("Job", 1), field("Job", 2), field("Job", 3), field("Job", 4), field("Worker", 0)}
	if len(r.Checked) != len(want) {
		t.Fatalf("checked %+v, want %+v", r.Checked, want)
	}
	for i, s := range want {
		if r.Checked[i].Site != s {
			t.Errorf("checked %d: %+v, want %+v", i, r.Checked[i].Site, s)
		}
	}
	if g := string(r.Checked[0].CheckedExpr); !strings.Contains(g, `"multiply_int64"`) {
		t.Errorf("old.cost * 100: %s", g)
	}

	r = read(t, "bad_migration.cel.json")
	if len(r.Checked) != 0 {
		t.Errorf("checked: %+v", r.Checked)
	}
	msgs := []string{
		"`*` is not supported, except in a migration as an integer literal times a value",
		"`/` is not supported",
		"expression has type string, want int",
		"a bool value is `true`, `false`, `old.flag` or `!old.flag`",
		"undefined field 'nope'",
		"`*` is not supported, except in a migration",
		"`state` is only compared with an enum value",
		"a time is `event.time` or an old field like `old.placed_at`",
		"a time is `event.time` or an old field like `old.placed_at`",
	}
	if len(r.Errors) != len(msgs) {
		t.Fatalf("%d errors, want %d: %+v", len(r.Errors), len(msgs), r.Errors)
	}
	for i, m := range msgs {
		if e := r.Errors[i]; e.Site != field("Job", i) || !strings.Contains(e.Message, m) {
			t.Errorf("error %d: %+v, want %q at %+v", i, e, m, field("Job", i))
		}
	}
}
