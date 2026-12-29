// Command celcheck type-checks the CEL of a conform model and writes each expression's cel-spec
// CheckedExpr (protojson) for the Rust front end.
//
//	celcheck --descriptor-set model.pb [--descriptor-set dep.pb ...] --out model.cel.json
//	celcheck --descriptor-set old.pb [...] --migration m.migration.txtpb --out m.cel.json
//
// The descriptor sets together hold the model and every file it imports (proto_library's
// transitive sets, or one `protoc --include_imports` set). Checked are the guards, set values and `emit` literals of a
// step, the invariants of an object or a place, the (buf.validate.message) rules of an object, the `leave_by` of a
// state, a place or a channel, and the request that each receiver of a channel gets. Types come from the descriptor
// sets and guards. The firing time `event.time` can be read in an action guard, a set value and in the `leave_by` of a channel.
//
// With --migration the descriptor sets are the OLD model's, and only the migration is checked:
// each `field { value }` of a conform.Migration textproto is an integer expression (or a bool form) over `old`, the old
// object message. Sites are `{<type name>, "conform.migration.field", <index in its type block>}`.
//
// CEL errors are data: each is an entry of `errors` with its site and its 1-based line and column
// within the expression; the exit status is 0. Only unreadable inputs exit with 2.
package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"regexp"
	"sort"
	"strings"
	"time"
	"unicode"

	"github.com/google/cel-go/cel"
	celast "github.com/google/cel-go/common/ast"
	"github.com/google/cel-go/common/overloads"
	"github.com/google/cel-go/common/types"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/encoding/prototext"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

// Site names where an expression is: the rpc or message (full name), the option and its field
// (e.g. `conform.action.guard`, `conform.action.set`, `conform.message.invariant`, `buf.validate.message.cel`),
// and the index in that repeated option.
type Site struct {
	Element string `json:"element"`
	Option  string `json:"option"`
	Index   int    `json:"index"`
}

type Checked struct {
	Site        Site            `json:"site"`
	Expression  string          `json:"expression"`
	CheckedExpr json.RawMessage `json:"checkedExpr"`
}

type Error struct {
	Site    Site   `json:"site"`
	Line    int    `json:"line"`
	Column  int    `json:"column"`
	Message string `json:"message"`
}

type Report struct {
	Checked []Checked `json:"checked"`
	Errors  []Error   `json:"errors"`
}

type sets []string

func (s *sets) String() string     { return strings.Join(*s, ",") }
func (s *sets) Set(v string) error { *s = append(*s, v); return nil }

func main() {
	var in sets
	flag.Var(&in, "descriptor-set", "serialized FileDescriptorSet (repeatable)")
	out := flag.String("out", "", "output file (model.cel.json)")
	migration := flag.String("migration", "", "conform.Migration textproto to check against the (old) model")
	flag.Parse()
	if len(in) == 0 || *out == "" {
		fmt.Fprintln(os.Stderr, "usage: celcheck --descriptor-set model.pb [...] --out model.cel.json")
		os.Exit(2)
	}
	files, err := load(in)
	if err != nil {
		fmt.Fprintln(os.Stderr, "celcheck:", err)
		os.Exit(2)
	}
	var r *Report
	if *migration != "" {
		var txt []byte
		if txt, err = os.ReadFile(*migration); err == nil {
			r, err = CheckMigration(files, txt)
		}
	} else {
		r, err = Check(files)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "celcheck:", err)
		os.Exit(2)
	}
	b, err := json.MarshalIndent(r, "", "  ")
	if err == nil {
		err = os.WriteFile(*out, append(b, '\n'), 0o644)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "celcheck:", err)
		os.Exit(2)
	}
}

func load(paths []string) (*protoregistry.Files, error) {
	var all descriptorpb.FileDescriptorSet
	seen := map[string]bool{}
	for _, p := range paths {
		b, err := os.ReadFile(p)
		if err != nil {
			return nil, err
		}
		var s descriptorpb.FileDescriptorSet
		if err := proto.Unmarshal(b, &s); err != nil {
			return nil, fmt.Errorf("%s: %w", p, err)
		}
		for _, f := range s.File {
			if !seen[f.GetName()] {
				seen[f.GetName()] = true
				all.File = append(all.File, f)
			}
		}
	}
	return protodesc.NewFiles(&all)
}

type model struct {
	files     *protoregistry.Files
	types     *dynamicpb.Types
	objects   map[protoreflect.FullName]protoreflect.FieldDescriptor // object -> its state field (nil if none)
	moved     map[protoreflect.FullName]bool                         // the messages that steps move or fields refer to
	report    Report
	migration bool
}

func newModel(files *protoregistry.Files) *model {
	m := &model{files: files, types: dynamicpb.NewTypes(files), objects: map[protoreflect.FullName]protoreflect.FieldDescriptor{}, moved: map[protoreflect.FullName]bool{}}
	for _, f := range sortedFiles(files) {
		for i := 0; i < f.Messages().Len(); i++ {
			for j := 0; j < f.Messages().Get(i).Fields().Len(); j++ {
				if ref := m.reference(f.Messages().Get(i).Fields().Get(j)); ref != "" {
					m.moved[m.object(f.Package(), ref)] = true
				}
			}
		}
		for i := 0; i < f.Services().Len(); i++ {
			for j := 0; j < f.Services().Get(i).Methods().Len(); j++ {
				md := f.Services().Get(i).Methods().Get(j)
				for _, place := range m.places(md) {
					if dot := strings.LastIndex(place.name, "."); dot > 0 {
						m.moved[m.object(md.ParentFile().Package(), place.name[:dot])] = true
					}
				}
			}
		}
	}
	m.report.Checked, m.report.Errors = []Checked{}, []Error{}
	return m
}

// sortedFiles lists files in a fixed order (RangeFiles has none; the output must not change
// between runs).
func sortedFiles(files *protoregistry.Files) []protoreflect.FileDescriptor {
	var fds []protoreflect.FileDescriptor
	files.RangeFiles(func(f protoreflect.FileDescriptor) bool {
		fds = append(fds, f)
		return true
	})
	sort.Slice(fds, func(i, j int) bool { return fds[i].Path() < fds[j].Path() })
	return fds
}

// addObject records an object: a message that a step moves or a field refers to.
func (m *model) addObject(md protoreflect.MessageDescriptor) bool {
	if !m.moved[md.FullName()] {
		return false
	}
	state := md.Fields().ByName("state")
	if state != nil && state.Enum() == nil {
		state = nil // the Rust front end reports it
	}
	m.objects[md.FullName()] = state
	return true
}

func CheckMigration(files *protoregistry.Files, txt []byte) (*Report, error) {
	m := newModel(files)
	m.migration = true
	d, err := files.FindDescriptorByName("conform.Migration")
	if err != nil {
		return nil, fmt.Errorf("the descriptor sets lack conform/options.proto: %w", err)
	}
	mig := dynamicpb.NewMessage(d.(protoreflect.MessageDescriptor))
	if err := (prototext.UnmarshalOptions{Resolver: m.types}).Unmarshal(txt, mig); err != nil {
		return nil, err
	}
	byName := map[string]protoreflect.MessageDescriptor{}
	for _, f := range sortedFiles(files) {
		var msgs []protoreflect.MessageDescriptor
		collect(f.Messages(), &msgs)
		for _, md := range msgs {
			if m.addObject(md) {
				byName[string(md.Name())] = md
			}
		}
	}
	base, err := cel.NewEnv(cel.TypeDescs(files))
	if err != nil {
		return nil, err
	}
	for _, t := range each(protoreflect.ValueOfMessage(mig), "type") {
		name := t.Message().Get(field(t.Message(), "name")).String()
		md, ok := byName[name]
		if !ok {
			continue // not a type of the old model: the Rust front end reports it
		}
		env, err := base.Extend(cel.Container(string(md.ParentFile().Package())), cel.Variable("old", cel.ObjectType(string(md.FullName()))),
			cel.Variable("event", cel.MapType(cel.StringType, cel.TimestampType)))
		if err != nil {
			return nil, err
		}
		for i, f := range each(t, "field") {
			src := f.Message().Get(field(f.Message(), "value")).String()
			m.compile(env, Site{name, "conform.migration.field", i}, src, nil, "", false)
		}
	}
	return &m.report, nil
}

func Check(files *protoregistry.Files) (*Report, error) {
	m := newModel(files)
	var msgs []protoreflect.MessageDescriptor
	var services []protoreflect.ServiceDescriptor
	for _, f := range sortedFiles(files) {
		collect(f.Messages(), &msgs)
		for i := 0; i < f.Services().Len(); i++ {
			services = append(services, f.Services().Get(i))
		}
	}
	for _, md := range msgs {
		m.addObject(md)
	}
	base, err := cel.NewEnv(cel.TypeDescs(files))
	if err != nil {
		return nil, err
	}
	withIDs, err := base.Extend(cel.CustomTypeProvider(ownIDs{base.CELTypeProvider(), m}))
	if err != nil {
		return nil, err
	}
	for _, md := range msgs {
		if _, ok := m.objects[md.FullName()]; !ok {
			continue
		}
		pkg := cel.Container(string(md.ParentFile().Package()))
		this := cel.Variable("this", cel.ObjectType(string(md.FullName())))
		at := func(opt string, i int) Site { return Site{string(md.FullName()), opt, i} }
		env, err := base.Extend(pkg, this)
		if err != nil {
			return nil, err
		}
		for i, src := range each(m.opt(md.Options(), "conform.message"), "invariant") {
			m.compile(env, at("conform.message.invariant", i), src.String(), cel.BoolType, "", false)
		}
		rules := m.opt(md.Options(), "buf.validate.message")
		for i, x := range each(rules, "cel") {
			m.compile(env, at("buf.validate.message.cel", i), x.Message().Get(field(x.Message(), "expression")).String(), cel.BoolType, "", false)
		}
		for i, x := range each(rules, "cel_expression") {
			m.compile(env, at("buf.validate.message.cel_expression", i), x.String(), cel.BoolType, "", false)
		}
		if st := m.objects[md.FullName()]; st != nil && st.Enum() != nil {
			vals := st.Enum().Values()
			for i := 0; i < vals.Len(); i++ {
				v := vals.Get(i)
				if src := text(m.opt(v.Options(), "conform.state"), "leave_by"); src != "" {
					m.compile(env, Site{string(md.FullName()), "conform.leave_by", int(v.Number())}, src, cel.TimestampType, "", false)
				}
			}
		}
	}
	for _, md := range msgs {
		place := m.placeOption(md)
		if !place.IsValid() {
			continue
		}
		vars := []cel.EnvOption{cel.Container(string(md.ParentFile().Package()))}
		for _, v := range m.placeFields(md, md.ParentFile().Package()) {
			vars = append(vars, cel.Variable(v.name, cel.ObjectType(string(v.object))))
		}
		env, err := base.Extend(vars...)
		if err != nil {
			return nil, err
		}
		if src := text(place, "leave_by"); src != "" {
			m.compile(env, Site{string(md.FullName()), "conform.leave_by", 0}, src, cel.TimestampType, "", false)
		}
		for i, src := range each(place, "invariant") {
			m.compile(env, Site{string(md.FullName()), "conform.place.invariant", i}, src.String(), cel.BoolType, "", false)
		}
	}
	for _, f := range sortedFiles(files) {
		if err := m.channels(base, f); err != nil {
			return nil, err
		}
	}
	for _, s := range services {
		for i := 0; i < s.Methods().Len(); i++ {
			if err := m.action(withIDs, s.Methods().Get(i)); err != nil {
				return nil, err
			}
		}
	}
	return &m.report, nil
}

func (m *model) action(env *cel.Env, md protoreflect.MethodDescriptor) error {
	act := m.step(md)
	if !act.IsValid() {
		return nil
	}
	req := md.Input()
	vars := []cel.EnvOption{cel.Container(string(md.ParentFile().Package())), cel.Variable("request", cel.ObjectType(string(req.FullName()))),
		// `event.time` is the only field; the walker accepts it in a timestamp initializer.
		cel.Variable("event", cel.MapType(cel.StringType, cel.TimestampType))}
	moved := m.variables(md)
	for _, v := range moved {
		if v.input {
			vars = append(vars, cel.Variable(v.name, cel.ObjectType(string(v.object))))
		}
	}
	env, err := env.Extend(vars...)
	if err != nil {
		return err
	}
	at := func(opt string, i int) Site { return Site{string(md.FullName()), opt, i} }
	for i, g := range each(act, "guard") {
		m.compile(env, at("conform.action.guard", i), g.String(), cel.BoolType, req.FullName(), true)
	}
	for i, sel := range each(act, "select") {
		if w := text(sel, "where"); w != "" {
			m.compile(env, at("conform.action.select", i), w, cel.BoolType, req.FullName(), true)
		}
	}
	for i, s := range each(act, "set") {
		m.set(env, at("conform.action.set", i), text(s, "field"), text(s, "to"), moved, req.FullName())
	}
	for i, emit := range each(act, "emit") {
		m.compileLiteral(env, at("conform.action.emit", i), emit.String(), "")
	}
	return nil
}

// set checks the new value of a field, `job.tries`. The Rust front end reports what is wrong with the field.
func (m *model) set(env *cel.Env, site Site, path, src string, moved []variable, request protoreflect.FullName) {
	name, attribute, _ := strings.Cut(path, ".")
	for _, v := range moved {
		if v.name != name {
			continue
		}
		f := m.messageDesc(v.object).Fields().ByName(protoreflect.Name(attribute))
		if f == nil || f == m.objects[v.object] {
			return
		}
		t, ok := env.CELTypeProvider().FindStructFieldType(string(v.object), attribute)
		if !ok {
			return
		}
		if m.reference(f) == "" {
			m.compile(env, site, src, t.Type, request, true)
			return
		}
		ast, iss := env.Compile(src)
		if iss.Err() != nil {
			for _, e := range iss.Errors() {
				m.report.Errors = append(m.report.Errors, Error{site, max(e.Location.Line(), 1), max(e.Location.Column()+1, 1), e.Message})
			}
			return
		}
		m.record(site, src, ast) // the front end wants a field of the request
		return
	}
}

// step is the option that makes an rpc a step.
func (m *model) step(md protoreflect.MethodDescriptor) protoreflect.Value {
	if o := m.opt(md.Options(), "conform.method"); o.IsValid() {
		if f := field(o.Message(), "action"); f != nil && o.Message().Has(f) {
			return o.Message().Get(f)
		}
	}
	return protoreflect.Value{}
}

// place is `Baking(first, oven)`: a state of an object or a message, and names for its variables.
type place struct {
	name  string
	vars  []string
	input bool
}

func (m *model) places(md protoreflect.MethodDescriptor) []place {
	var all []place
	for _, side := range []string{"input", "output"} {
		for _, v := range each(m.step(md), side) {
			for _, one := range strings.Split(v.String(), "|") {
				p := place{name: strings.TrimSpace(one), input: side == "input"}
				if name, inner, ok := strings.Cut(p.name, "("); ok && strings.HasSuffix(inner, ")") {
					p.name = strings.TrimSpace(name)
					for _, n := range strings.Split(strings.TrimSuffix(inner, ")"), ",") {
						p.vars = append(p.vars, strings.TrimSpace(n))
					}
				}
				all = append(all, p)
			}
		}
	}
	return all
}

type variable struct {
	name   string
	object protoreflect.FullName
	input  bool // the step takes it: a new object has no values to read
}

// variables are the objects in the places of a step. The Rust front end reports what is wrong with a place.
func (m *model) variables(md protoreflect.MethodDescriptor) []variable {
	pkg := md.ParentFile().Package()
	var out []variable
	seen := map[string]bool{"event": true, "request": true}
	for _, p := range m.places(md) {
		var all []variable
		if place := m.messageDesc(m.object(pkg, p.name)); place != nil {
			all = m.placeFields(place, pkg)
		} else if dot := strings.LastIndex(p.name, "."); dot > 0 {
			object := p.name[:dot]
			all = []variable{{name: snake(object[strings.LastIndex(object, ".")+1:]), object: m.object(pkg, object)}}
		}
		for i, v := range all {
			if p.vars != nil {
				if i >= len(p.vars) {
					break
				}
				v.name = p.vars[i]
			}
			if _, ok := m.objects[v.object]; ok && v.name != "" && !seen[v.name] {
				seen[v.name] = true
				v.input = p.input
				out = append(out, v)
			}
		}
	}
	return out
}

// reference is the object whose id a field holds, "" for another field.
func (m *model) reference(f protoreflect.FieldDescriptor) string {
	return text(m.opt(f.Options(), "conform.field"), "reference")
}

// ownIDs gives every object the field `id`, its own id, unless its message has a field of that name.
type ownIDs struct {
	types.Provider
	m *model
}

func (p ownIDs) FindStructFieldType(message, name string) (*types.FieldType, bool) {
	t, ok := p.Provider.FindStructFieldType(message, name)
	if _, object := p.m.objects[protoreflect.FullName(message)]; !ok && object && name == "id" {
		return &types.FieldType{Type: types.StringType}, true
	}
	return t, ok
}

// placeFields are the objects in a token of a place.
func (m *model) placeFields(place protoreflect.MessageDescriptor, pkg protoreflect.FullName) []variable {
	var out []variable
	for i := 0; i < place.Fields().Len(); i++ {
		f := place.Fields().Get(i)
		if ref := text(m.opt(f.Options(), "conform.field"), "reference"); ref != "" {
			out = append(out, variable{name: strings.TrimSuffix(string(f.Name()), "_id"), object: m.object(pkg, ref)})
		}
	}
	return out
}

func (m *model) placeOption(md protoreflect.MessageDescriptor) protoreflect.Value {
	o := m.opt(md.Options(), "conform.message")
	if !o.IsValid() || !o.Message().Has(field(o.Message(), "place")) {
		return protoreflect.Value{}
	}
	return o.Message().Get(field(o.Message(), "place"))
}

// text is a string field of an option, "" when there is none.
func text(option protoreflect.Value, name string) string {
	if !option.IsValid() {
		return ""
	}
	f := field(option.Message(), name)
	if f == nil {
		return ""
	}
	return option.Message().Get(f).String()
}

// snake is `task_list` for `TaskList`.
func snake(name string) string {
	var out strings.Builder
	for i, ch := range name {
		if i != 0 && unicode.IsUpper(ch) {
			out.WriteByte('_')
		}
		out.WriteRune(unicode.ToLower(ch))
	}
	return out.String()
}

func (m *model) channels(base *cel.Env, f protoreflect.FileDescriptor) error {
	for i, ch := range each(m.opt(f.Options(), "conform.file"), "channel") {
		cm := ch.Message()
		msg := m.messageDesc(protoreflect.FullName(cm.Get(field(cm, "from")).String()))
		if msg == nil {
			continue // the Rust front end reports the unknown message
		}
		vars := []cel.EnvOption{cel.Container(string(f.Package()))}
		for j := 0; j < msg.Fields().Len(); j++ {
			name := string(msg.Fields().Get(j).Name())
			if fieldType, ok := base.CELTypeProvider().FindStructFieldType(string(msg.FullName()), name); ok {
				vars = append(vars, cel.Variable(name, fieldType.Type))
			}
		}
		env, err := base.Extend(vars...)
		if err != nil {
			return err
		}
		if src := cm.Get(field(cm, "leave_by")).String(); src != "" {
			// Only the time of the sending firing: a message carries no times.
			sent, err := base.Extend(cel.Variable("event", cel.MapType(cel.StringType, cel.TimestampType)))
			if err != nil {
				return err
			}
			m.compile(sent, Site{fmt.Sprintf("%s#%d", f.Path(), i), "conform.channel.leave_by", 0}, src, cel.TimestampType, "", false)
		}
		receivers := func(option, name string) {
			for j, r := range each(ch, name) {
				dot := strings.LastIndex(r.String(), ".")
				if dot < 0 {
					continue // the Rust front end reports it
				}
				svc, rpc := r.String()[:dot], r.String()[dot+1:]
				s, ok := m.descriptor(protoreflect.FullName(svc)).(protoreflect.ServiceDescriptor)
				if !ok {
					continue // the Rust front end reports the unknown rpc
				}
				method := s.Methods().ByName(protoreflect.Name(rpc))
				if method == nil {
					continue
				}
				site := Site{fmt.Sprintf("%s#%d", f.Path(), i), option, j}
				m.compileLiteral(env, site, sameFields(msg, method.Input()), method.Input().FullName())
			}
		}
		receivers("conform.channel.request", "to")
		receivers("conform.channel.on_leave_by.request", "on_leave_by")
	}
	return nil
}

// sameFields is a request with every field of the message that has the same name. The Rust front end writes the same text.
func sameFields(msg, request protoreflect.MessageDescriptor) string {
	var set []string
	for i := 0; i < request.Fields().Len(); i++ {
		name := request.Fields().Get(i).Name()
		if msg.Fields().ByName(name) != nil {
			set = append(set, fmt.Sprintf("%s: %s", name, name))
		}
	}
	return fmt.Sprintf(".%s{%s}", request.FullName(), strings.Join(set, ", "))
}

func (m *model) descriptor(n protoreflect.FullName) protoreflect.Descriptor {
	d, err := m.files.FindDescriptorByName(n)
	if err != nil {
		return nil
	}
	return d
}

func (m *model) messageDesc(n protoreflect.FullName) protoreflect.MessageDescriptor {
	md, _ := m.descriptor(n).(protoreflect.MessageDescriptor)
	return md
}

func collect(l protoreflect.MessageDescriptors, out *[]protoreflect.MessageDescriptor) {
	for i := 0; i < l.Len(); i++ {
		*out = append(*out, l.Get(i))
		collect(l.Get(i).Messages(), out)
	}
}

func (m *model) object(pkg protoreflect.FullName, name string) protoreflect.FullName {
	if full := pkg.Append(protoreflect.Name(name)); pkg != "" && m.isMessage(full) {
		return full
	}
	return protoreflect.FullName(name)
}

func isWellKnown(f protoreflect.FieldDescriptor, name protoreflect.FullName) bool {
	return !f.IsList() && !f.IsMap() && f.Message() != nil && f.Message().FullName() == name
}

func (m *model) isMessage(n protoreflect.FullName) bool {
	d, err := m.files.FindDescriptorByName(n)
	_, ok := d.(protoreflect.MessageDescriptor)
	return err == nil && ok
}

// opt is extension `name` of an options message, decoded against the descriptor sets' own
// descriptors (no generated code); the invalid Value when unset.
func (m *model) opt(opts proto.Message, name string) protoreflect.Value {
	xt, err := m.types.FindExtensionByName(protoreflect.FullName(name))
	if err != nil || opts == nil {
		return protoreflect.Value{}
	}
	d, err := m.files.FindDescriptorByName(opts.ProtoReflect().Descriptor().FullName())
	if err != nil {
		return protoreflect.Value{}
	}
	dm := dynamicpb.NewMessage(d.(protoreflect.MessageDescriptor))
	b, err := proto.Marshal(opts)
	if err != nil || (proto.UnmarshalOptions{Resolver: m.types}).Unmarshal(b, dm) != nil {
		return protoreflect.Value{}
	}
	if !dm.Has(xt.TypeDescriptor()) {
		return protoreflect.Value{}
	}
	return dm.Get(xt.TypeDescriptor())
}

func field(m protoreflect.Message, name string) protoreflect.FieldDescriptor {
	return m.Descriptor().Fields().ByName(protoreflect.Name(name))
}

func each(v protoreflect.Value, name string) []protoreflect.Value {
	if !v.IsValid() {
		return nil
	}
	var l protoreflect.List
	if name == "" {
		l = v.List()
	} else {
		f := field(v.Message(), name)
		if f == nil || !f.IsList() {
			return nil
		}
		l = v.Message().Get(f).List()
	}
	out := make([]protoreflect.Value, l.Len())
	for i := range out {
		out[i] = l.Get(i)
	}
	return out
}

// compile checks src at site: CEL types, then the accepted subset; on success it records the
// CheckedExpr. request is the action's request message (empty outside actions); guard marks what `||` and `!` are not allowed in.
func (m *model) compile(env *cel.Env, site Site, src string, want *cel.Type, request protoreflect.FullName, guard bool) {
	ast, iss := env.Compile(src)
	if iss.Err() != nil {
		for _, e := range iss.Errors() {
			// Without a place in the expression, both are -1.
			m.report.Errors = append(m.report.Errors, Error{site, max(e.Location.Line(), 1), max(e.Location.Column()+1, 1), e.Message})
		}
		return
	}
	w := &walker{m: m, a: ast.NativeRep(), site: site, request: request,
		time: (want != nil && (want.IsExactType(cel.TimestampType) || want.IsExactType(cel.DurationType))) || site.Option == "conform.action.guard", data: guard}
	// A nil want is a migration field: an integer expression, or one of the few forms of a bool or a time.
	out := ast.OutputType()
	switch {
	case want == nil && out.IsExactType(cel.BoolType):
		w.boolForm(w.a.Expr())
	case want == nil && (out.IsExactType(cel.TimestampType) || out.IsExactType(cel.DurationType)):
		w.timeForm(w.a.Expr())
	case want == nil && !out.IsExactType(cel.IntType):
		w.bad(w.a.Expr(), fmt.Sprintf("expression has type %s, want int, bool, timestamp or duration", out))
	case want != nil && !out.IsExactType(want):
		w.bad(w.a.Expr(), fmt.Sprintf("expression has type %s, want %s", out, want))
	case site.Option == "conform.action.select":
		if root := w.a.Expr(); root.Kind() == celast.CallKind && w.overload(root) == overloads.Equals {
			args := root.AsCall().Args()
			w.equality(root, args[0], args[1])
		} else {
			w.bad(w.a.Expr(), "`where` in `select` must be a single reference equality `==`, like `picked.order_id == request.order_id`")
		}
	default:
		w.expr(w.a.Expr())
	}
	if len(w.errs) > 0 {
		m.report.Errors = append(m.report.Errors, w.errs...)
		return
	}
	m.record(site, src, ast)
}

func (m *model) compileLiteral(env *cel.Env, site Site, src string, want protoreflect.FullName) {
	ast, iss := env.Compile(src)
	if iss.Err() != nil {
		for _, e := range iss.Errors() {
			m.report.Errors = append(m.report.Errors, Error{site, max(e.Location.Line(), 1), max(e.Location.Column()+1, 1), e.Message})
		}
		return
	}
	w := &walker{m: m, a: ast.NativeRep(), site: site}
	root := w.a.Expr()
	switch {
	case root.Kind() != celast.StructKind:
		w.bad(root, "expected a protobuf message literal")
	case want != "" && root.AsStruct().TypeName() != string(want):
		w.bad(root, fmt.Sprintf("receiver request must construct %s, got %s", want, root.AsStruct().TypeName()))
	default:
		seen := map[string]bool{}
		for _, entry := range root.AsStruct().Fields() {
			f := entry.AsStructField()
			if seen[f.Name()] {
				w.bad(f.Value(), fmt.Sprintf("field %q is assigned twice", f.Name()))
			}
			seen[f.Name()] = true
		}
	}
	if len(w.errs) > 0 {
		m.report.Errors = append(m.report.Errors, w.errs...)
		return
	}
	m.record(site, src, ast)
}

func (m *model) record(site Site, src string, ast *cel.Ast) {
	ce, err := cel.AstToCheckedExpr(ast)
	if err == nil {
		var b []byte
		if b, err = protojson.Marshal(ce); err == nil {
			m.report.Checked = append(m.report.Checked, Checked{site, src, b})
			return
		}
	}
	m.report.Errors = append(m.report.Errors, Error{site, 1, 1, err.Error()})
}

// walker enforces the CEL subset the IR can express: integer arithmetic (+, -) and comparisons on integer attributes of
// objects and the request, `&&` (`||` and `!` only in invariants), `x.state ==` an enum value, and a reference compared
// with an id. Invariants see only objects: their states and attributes.
type walker struct {
	m       *model
	a       *celast.AST
	site    Site
	request protoreflect.FullName
	data    bool // a guard or a set value: no `||` or `!`
	time    bool // the value is a timestamp or duration: time fields and arithmetic are allowed
	errs    []Error
}

func (w *walker) boolForm(e celast.Expr) {
	flag := func(e celast.Expr) bool {
		if !isMember(e, "old") {
			return false
		}
		f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
		return f != nil && !f.IsList() && !f.IsMap() && f.Kind() == protoreflect.BoolKind
	}
	switch {
	case e.Kind() == celast.LiteralKind, flag(e):
	case e.Kind() == celast.CallKind && w.overload(e) == overloads.LogicalNot && flag(e.AsCall().Args()[0]):
	default:
		w.bad(e, "a bool value is `true`, `false`, `old.flag` or `!old.flag`")
	}
}

func (w *walker) timeForm(e celast.Expr) {
	if !isMember(e, "old") && !(isMember(e, "event") && e.AsSelect().FieldName() == "time") {
		w.bad(e, "a time is `event.time` or an old field like `old.placed_at`")
	}
}

func isMember(e celast.Expr, name string) bool {
	return e.Kind() == celast.SelectKind && !e.AsSelect().IsTestOnly() && e.AsSelect().Operand().Kind() == celast.IdentKind && e.AsSelect().Operand().AsIdent() == name
}

func (w *walker) bad(e celast.Expr, msg string) {
	l := w.a.SourceInfo().GetStartLocation(e.ID())
	w.errs = append(w.errs, Error{w.site, l.Line(), l.Column() + 1, msg})
}

func (w *walker) overload(e celast.Expr) string {
	if r := w.a.ReferenceMap()[e.ID()]; r != nil && len(r.OverloadIDs) == 1 {
		return r.OverloadIDs[0]
	}
	return ""
}

func (w *walker) isObject(t *types.Type) bool {
	if t.Kind() != types.StructKind {
		return false
	}
	_, ok := w.m.objects[protoreflect.FullName(t.TypeName())]
	return ok
}

func (w *walker) expr(e celast.Expr) {
	switch e.Kind() {
	case celast.LiteralKind:
		switch e.AsLiteral().(type) {
		case types.Int, types.Bool:
		default:
			w.bad(e, "only integer and bool literals are supported")
		}
	case celast.IdentKind, celast.SelectKind:
		w.value(e)
	case celast.CallKind:
		w.call(e)
	case celast.ComprehensionKind:
		w.bad(e, "macros such as all() and exists() are not supported")
	default:
		w.bad(e, "list, map and message literals are not supported")
	}
}

func (w *walker) value(e celast.Expr) {
	if r := w.a.ReferenceMap()[e.ID()]; r != nil && r.Value != nil {
		w.bad(e, "an enum value is only compared with a `state` field, like `x.state == "+r.Name+"`")
		return
	}
	t := w.a.GetType(e.ID())
	if e.Kind() == celast.IdentKind {
		switch {
		case w.isObject(t):
		case w.request != "" && t.TypeName() == string(w.request):
			w.bad(e, "read fields of the request, like `request.q`")
		default:
			w.bad(e, fmt.Sprintf("`%s` is not an object", e.AsIdent()))
		}
		return
	}
	s := e.AsSelect()
	if s.IsTestOnly() {
		w.bad(e, "has() is not supported")
		return
	}
	if op := s.Operand(); op.Kind() == celast.IdentKind && op.AsIdent() == "event" {
		if s.FieldName() != "time" || !w.time {
		w.bad(e, "`event.time` is the firing's time, read in a timestamp or duration `set` or action guard")
		}
		return
	}
	if w.isState(e) {
		w.bad(e, "`state` is only compared with an enum value, like `x.state == pkg.XState.X_STATE_S`")
		return
	}
	op := s.Operand()
	ot := w.a.GetType(op.ID())
	if op.Kind() != celast.IdentKind || !(w.isObject(ot) || (w.request != "" && ot.TypeName() == string(w.request))) {
		w.bad(e, "only attributes of objects and fields of the request can be read")
		return
	}
	if f := w.fieldOf(ot, s.FieldName()); f == nil || f.IsList() || f.IsMap() || !(intKind(f.Kind()) || f.Kind() == protoreflect.BoolKind || (w.time && (isWellKnown(f, "google.protobuf.Timestamp") || isWellKnown(f, "google.protobuf.Duration")))) {
		w.bad(e, fmt.Sprintf("field `%s` is not an integer (int32, int64, sint32, sint64, sfixed32 or sfixed64) or a bool, nor a timestamp or duration where a `set`, `leave_by` or guard takes one", s.FieldName()))
	}
}

func intKind(k protoreflect.Kind) bool {
	switch k {
	case protoreflect.Int32Kind, protoreflect.Int64Kind, protoreflect.Sint32Kind, protoreflect.Sint64Kind,
		protoreflect.Sfixed32Kind, protoreflect.Sfixed64Kind:
		return true
	}
	return false
}

func (w *walker) fieldOf(t *types.Type, name string) protoreflect.FieldDescriptor {
	d, err := w.m.files.FindDescriptorByName(protoreflect.FullName(t.TypeName()))
	md, ok := d.(protoreflect.MessageDescriptor)
	if err != nil || !ok {
		return nil
	}
	return md.Fields().ByName(protoreflect.Name(name))
}

func (w *walker) isState(e celast.Expr) bool {
	if e.Kind() != celast.SelectKind || e.AsSelect().IsTestOnly() {
		return false
	}
	t := w.a.GetType(e.AsSelect().Operand().ID())
	if !w.isObject(t) {
		return false
	}
	st := w.m.objects[protoreflect.FullName(t.TypeName())]
	return st != nil && string(st.Name()) == e.AsSelect().FieldName()
}

func (w *walker) object(e celast.Expr) {
	if e.Kind() != celast.IdentKind || !w.isObject(w.a.GetType(e.ID())) {
		w.bad(e, "expected an object variable")
	}
}

func isIntLiteral(e celast.Expr) bool {
	_, ok := e.AsLiteral().(types.Int)
	return e.Kind() == celast.LiteralKind && ok
}

func (w *walker) call(e celast.Expr) {
	c := e.AsCall()
	args := c.Args()
	switch id := w.overload(e); id {
	case overloads.LogicalAnd:
		w.expr(args[0])
		w.expr(args[1])
	case overloads.LogicalOr, overloads.LogicalNot:
		if w.data && id == overloads.LogicalNot && args[0].Kind() == celast.SelectKind {
			w.expr(args[0])
			return
		}
		if w.data {
			w.bad(e, "`||` and `!` are allowed in invariants; split a guard into several guards")
			return
		}
		for _, a := range args {
			w.expr(a)
		}
	case overloads.AddInt64, overloads.SubtractInt64, overloads.NegateInt64,
		overloads.LessInt64, overloads.LessEqualsInt64, overloads.GreaterInt64, overloads.GreaterEqualsInt64:
		for _, a := range args {
			w.expr(a)
		}
	case overloads.AddTimestampDuration, overloads.AddDurationTimestamp, overloads.AddDurationDuration,
		overloads.SubtractTimestampDuration, overloads.SubtractTimestampTimestamp, overloads.SubtractDurationDuration:
		for _, a := range args {
			w.expr(a)
		}
	case overloads.LessTimestamp, overloads.LessEqualsTimestamp, overloads.GreaterTimestamp, overloads.GreaterEqualsTimestamp,
		overloads.LessDuration, overloads.LessEqualsDuration, overloads.GreaterDuration, overloads.GreaterEqualsDuration:
		for _, a := range args {
			w.expr(a)
		}
	case overloads.StringToDuration:
		w.duration(e, args[0])
	case overloads.MultiplyInt64:
		// A migration scales stored integers (`old.q * 1000`); a product of two values is not linear.
		if !w.m.migration || isIntLiteral(args[0]) == isIntLiteral(args[1]) {
			w.bad(e, "`*` is not supported, except in a migration as an integer literal times a value, like `old.q * 1000`")
			return
		}
		w.expr(args[0])
		w.expr(args[1])
	case overloads.Equals, overloads.NotEquals:
		w.equality(e, args[0], args[1])
	default:
		w.bad(e, fmt.Sprintf("%s is not supported", operator(c.FunctionName())))
	}
}

var durationText = regexp.MustCompile(`^-?([0-9]+(\.[0-9]+)?(ms|h|m|s))+$`)

func (w *walker) duration(e, arg celast.Expr) {
	s, ok := arg.AsLiteral().(types.String)
	if arg.Kind() != celast.LiteralKind || !ok {
		w.bad(e, "`duration(...)` takes a string literal, like `duration(\"24h\")`")
		return
	}
	d, err := time.ParseDuration(string(s))
	if !durationText.MatchString(string(s)) || err != nil || d%time.Millisecond != 0 {
		w.bad(e, fmt.Sprintf("duration %q is not a whole number of milliseconds in hours (h), minutes (m), seconds (s) and milliseconds (ms)", string(s)))
	}
}

func operator(fn string) string {
	if t := strings.ReplaceAll(fn, "_", ""); t != fn && t != "" {
		return "`" + t + "`"
	}
	return "`" + fn + "`"
}

func (w *walker) equality(e, l, r celast.Expr) {
	if w.isState(l) || w.isState(r) {
		st, v := l, r
		if !w.isState(l) {
			st, v = r, l
		}
		w.object(st.AsSelect().Operand())
		en := w.m.objects[protoreflect.FullName(w.a.GetType(st.AsSelect().Operand().ID()).TypeName())].Enum()
		// CEL names an enum value `<enum full name>.<value name>`.
		ref := w.a.ReferenceMap()[v.ID()]
		ok := ref != nil && ref.Value != nil && strings.HasPrefix(ref.Name, string(en.FullName())+".")
		if ok {
			ev := en.Values().ByName(protoreflect.Name(strings.TrimPrefix(ref.Name, string(en.FullName())+".")))
			ok = ev != nil && ev.Number() != 0
		}
		if !ok {
			w.bad(v, fmt.Sprintf("`state` is compared with a state of %s, like `%s`", en.FullName(), stateExample(en)))
		}
		return
	}
	lt, rt := w.a.GetType(l.ID()), w.a.GetType(r.ID())
	switch {
	case w.site.Option == "conform.action.select":
		if w.overload(e) != overloads.Equals {
			w.bad(e, "`where` in `select` must be an equality `==` of references")
			return
		}
		if w.isID(l) && w.isReference(r) || w.isReference(l) && w.isID(r) {
			return
		}
		if w.isReference(l) && w.isReference(r) {
			if w.referenceType(l) != w.referenceType(r) {
				w.bad(e, "references in `select` must name the same kind of object")
			}
			return
		}
		if w.isReference(l) && w.isRequestString(r) || w.isRequestString(l) && w.isReference(r) {
			if w.isRequestReference(l) && w.isReference(r) && w.requestReferenceType(l) != w.referenceType(r) ||
				w.isReference(l) && w.isRequestReference(r) && w.referenceType(l) != w.requestReferenceType(r) {
				w.bad(e, "references in `select` must name the same kind of object")
			}
			return
		}
		w.bad(e, "`where` in `select` compares a reference with a request reference, an object id, or another reference, like `picked.order_id == request.order_id`")
	case lt.Kind() == types.IntKind && rt.Kind() == types.IntKind,
		lt.Kind() == types.BoolKind && rt.Kind() == types.BoolKind,
		lt.IsExactType(cel.TimestampType) && rt.IsExactType(cel.TimestampType),
		lt.IsExactType(cel.DurationType) && rt.IsExactType(cel.DurationType):
		w.expr(l)
		w.expr(r)
	case w.site.Option == "conform.action.guard" && (w.isID(l) && w.isReference(r) || w.isReference(l) && w.isID(r)):
	case w.site.Option == "conform.action.guard" && w.isReference(l) && w.isReference(r):
		if w.referenceType(l) != w.referenceType(r) {
			w.bad(e, "references in a guard must name the same kind of object")
		}
	default:
		msg := "`==` and `!=` compare integers, bools, or a `state` with an enum value"
		if w.site.Option == "conform.action.guard" {
			msg += ", or a reference with an id, like `job.owner_id == owner.id`"
		}
		w.bad(e, msg)
	}
}

// isID says whether e is `x.id`, the id of the object x.
func (w *walker) isID(e celast.Expr) bool {
	return w.ofObject(e) && e.AsSelect().FieldName() == "id" && w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), "id") == nil
}

func (w *walker) isReference(e celast.Expr) bool {
	if !w.ofObject(e) {
		return false
	}
	f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
	return f != nil && !f.IsList() && w.m.reference(f) != ""
}

func (w *walker) referenceType(e celast.Expr) string {
	if !w.isReference(e) {
		return ""
	}
	f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
	return string(w.m.object(f.Parent().ParentFile().Package(), w.m.reference(f)))
}

func (w *walker) isRequestString(e celast.Expr) bool {
	if !isMember(e, "request") {
		return false
	}
	f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
	return f != nil && !f.IsList() && !f.IsMap() && f.Kind() == protoreflect.StringKind
}

func (w *walker) isRequestReference(e celast.Expr) bool {
	if !w.isRequestString(e) {
		return false
	}
	f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
	return f != nil && w.m.reference(f) != ""
}

func (w *walker) requestReferenceType(e celast.Expr) string {
	if !w.isRequestReference(e) {
		return ""
	}
	f := w.fieldOf(w.a.GetType(e.AsSelect().Operand().ID()), e.AsSelect().FieldName())
	return string(w.m.object(f.Parent().ParentFile().Package(), w.m.reference(f)))
}

func (w *walker) ofObject(e celast.Expr) bool {
	return e.Kind() == celast.SelectKind && !e.AsSelect().IsTestOnly() && e.AsSelect().Operand().Kind() == celast.IdentKind &&
		w.isObject(w.a.GetType(e.AsSelect().Operand().ID()))
}

func stateExample(e protoreflect.EnumDescriptor) string {
	if e.Values().Len() > 1 {
		return string(e.FullName()) + "." + string(e.Values().Get(1).Name())
	}
	return string(e.FullName()) + ".<VALUE>"
}
