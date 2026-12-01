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
}
// ---
fn main() {}

// The From impls between v1alpha1 and v1alpha2 are skipped and implemented manually instead.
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
