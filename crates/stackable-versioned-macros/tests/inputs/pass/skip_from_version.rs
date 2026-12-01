use stackable_versioned::versioned;
// ---
#[versioned(
    version(name = "v1alpha1", skip(from)),
    version(name = "v1alpha2"),
    version(name = "v1beta1")
)]
// ---
mod versioned {
    struct Foo {
        #[versioned(removed(in = "v1alpha2"))]
        bar: usize,

        #[versioned(added(in = "v1alpha2"))]
        baz: usize,

        #[versioned(added(in = "v1beta1"))]
        qux: String,
    }

    enum Mode {
        #[versioned(changed(in = "v1alpha2", previous_name = "PrevA"))]
        A,
        B,
    }
}
// ---
fn main() {}

// The From impls of all containers between v1alpha1 and v1alpha2 are skipped and implemented
// manually instead.
impl From<v1alpha1::Foo> for v1alpha2::Foo {
    fn from(foo: v1alpha1::Foo) -> Self {
        Self { baz: foo.bar }
    }
}

impl From<v1alpha2::Foo> for v1alpha1::Foo {
    fn from(foo: v1alpha2::Foo) -> Self {
        Self { bar: foo.baz }
    }
}

impl From<v1alpha1::Mode> for v1alpha2::Mode {
    fn from(mode: v1alpha1::Mode) -> Self {
        match mode {
            v1alpha1::Mode::PrevA => Self::A,
            v1alpha1::Mode::B => Self::B,
        }
    }
}

impl From<v1alpha2::Mode> for v1alpha1::Mode {
    fn from(mode: v1alpha2::Mode) -> Self {
        match mode {
            v1alpha2::Mode::A => Self::PrevA,
            v1alpha2::Mode::B => Self::B,
        }
    }
}
