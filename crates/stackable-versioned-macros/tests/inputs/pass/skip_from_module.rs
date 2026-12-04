use stackable_versioned::versioned;
// ---
#[versioned(version(name = "v1alpha1"), version(name = "v1alpha2"), skip(from))]
// ---
mod versioned {
    struct Foo {
        #[versioned(added(in = "v1alpha2"))]
        bar: usize,

        baz: Baz,
    }

    enum Baz {
        #[versioned(changed(in = "v1alpha2", previous_name = "PrevA"))]
        A,
        B,
    }
}
// ---
fn main() {}

// The From impls of all containers are skipped and implemented manually instead.
impl From<v1alpha1::Foo> for v1alpha2::Foo {
    fn from(foo: v1alpha1::Foo) -> Self {
        Self {
            bar: 42,
            baz: foo.baz.into(),
        }
    }
}

impl From<v1alpha2::Foo> for v1alpha1::Foo {
    fn from(foo: v1alpha2::Foo) -> Self {
        Self {
            baz: foo.baz.into(),
        }
    }
}

impl From<v1alpha1::Baz> for v1alpha2::Baz {
    fn from(baz: v1alpha1::Baz) -> Self {
        match baz {
            v1alpha1::Baz::PrevA => Self::A,
            v1alpha1::Baz::B => Self::B,
        }
    }
}

impl From<v1alpha2::Baz> for v1alpha1::Baz {
    fn from(baz: v1alpha2::Baz) -> Self {
        match baz {
            v1alpha2::Baz::A => Self::PrevA,
            v1alpha2::Baz::B => Self::B,
        }
    }
}
