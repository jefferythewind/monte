use super::BookOrder;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A level's resting orders, shared between copies of a book.
///
/// The engine keeps a copy of a feed for every update in a packet, so the
/// next update to that side copies the side. Sharing each level's orders
/// makes that copy one pointer per level; a level's orders are copied only
/// when the copy changes them. It formats, serializes and compares like a
/// `Vec`.
///
/// A level of one order, which is every level of an aggregate venue's book,
/// holds it inline: such a level is made, changed, and dropped many times a
/// second at a deep book's edge, and a shared slice cost an allocation, a
/// free, and an atomic reference count each time. More orders share a slice
/// rather than a `Vec`, so such a level is still one allocation: replay holds
/// millions of snapshot levels. Changing a slice's length rebuilds it, which
/// is cheap for the few orders a level holds.
#[derive(Clone)]
pub struct BookOrders(Repr);

#[derive(Clone)]
enum Repr {
    One(BookOrder),
    Many(Arc<[BookOrder]>),
}

impl Default for BookOrders {
    fn default() -> Self {
        Self(Repr::Many(Arc::default()))
    }
}

impl PartialEq for BookOrders {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl BookOrders {
    /// Appends one order, rebuilding the shared slice. Building a level from
    /// scratch gathers its orders into a `Vec` and goes through
    /// `FeedBookLevel::new` instead, which rebuilds once rather than once per
    /// order.
    pub fn push(&mut self, order: BookOrder) {
        self.edit(|orders| orders.push(order));
    }

    /// Keeps the orders `keep` accepts. `keep` is called twice per order
    /// when it rejects one, so it must not have side effects.
    pub fn retain(&mut self, mut keep: impl FnMut(&BookOrder) -> bool) {
        if self.iter().all(&mut keep) {
            return;
        }
        self.edit(|orders| orders.retain(|order| keep(order)));
    }

    /// Moves every order in `other` onto the end of these.
    pub fn append(&mut self, other: &mut Self) {
        if other.is_empty() {
            return;
        }
        let moved = std::mem::take(other);
        self.edit(|orders| orders.extend_from_slice(&moved));
    }

    fn edit(&mut self, change: impl FnOnce(&mut Vec<BookOrder>)) {
        let mut orders = self.to_vec();
        change(&mut orders);
        *self = orders.into();
    }
}

impl Deref for BookOrders {
    type Target = [BookOrder];

    fn deref(&self) -> &[BookOrder] {
        match &self.0 {
            Repr::One(order) => std::slice::from_ref(order),
            Repr::Many(orders) => orders,
        }
    }
}

impl DerefMut for BookOrders {
    fn deref_mut(&mut self) -> &mut [BookOrder] {
        match &mut self.0 {
            Repr::One(order) => std::slice::from_mut(order),
            Repr::Many(orders) => Arc::make_mut(orders),
        }
    }
}

impl From<Vec<BookOrder>> for BookOrders {
    fn from(mut orders: Vec<BookOrder>) -> Self {
        match orders.len() {
            1 => Self(Repr::One(orders.pop().expect("one order"))),
            _ => Self(Repr::Many(orders.into())),
        }
    }
}

/// One allocation at most, where a `Vec` is built and then copied into the
/// shared slice: a snapshot of tens of thousands of levels builds one per
/// level.
impl<const N: usize> From<[BookOrder; N]> for BookOrders {
    fn from(orders: [BookOrder; N]) -> Self {
        if N == 1 {
            let order = orders.into_iter().next().expect("one order");
            return Self(Repr::One(order));
        }
        Self(Repr::Many(Arc::from(orders)))
    }
}

impl PartialEq<Vec<BookOrder>> for BookOrders {
    fn eq(&self, other: &Vec<BookOrder>) -> bool {
        **self == **other
    }
}

impl<'a> IntoIterator for &'a BookOrders {
    type Item = &'a BookOrder;
    type IntoIter = std::slice::Iter<'a, BookOrder>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut BookOrders {
    type Item = &'a mut BookOrder;
    type IntoIter = std::slice::IterMut<'a, BookOrder>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl fmt::Debug for BookOrders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl Serialize for BookOrders {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BookOrders {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orders(ids: &[&str]) -> BookOrders {
        ids.iter()
            .map(|id| BookOrder::new(*id, 1.0))
            .collect::<Vec<_>>()
            .into()
    }

    fn shares_orders(left: &BookOrders, right: &BookOrders) -> bool {
        match (&left.0, &right.0) {
            (Repr::Many(left), Repr::Many(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }

    #[test]
    fn a_level_of_one_order_holds_it_inline_and_changes_it_in_place() {
        let mut one = BookOrders::from([BookOrder::aggregate(1.0)]);
        assert!(matches!(one.0, Repr::One(_)));
        let copy = one.clone();
        one[0].quantity = 2.0;
        assert_eq!(copy[0].quantity, 1.0);
        assert_eq!(one[0].quantity, 2.0);
        // Growing past one order moves to a shared slice, and back again.
        one.push(BookOrder::aggregate(3.0));
        assert!(matches!(one.0, Repr::Many(_)));
        one.retain(|order| order.quantity == 3.0);
        assert!(matches!(one.0, Repr::One(_)));
        assert_eq!(one, vec![BookOrder::aggregate(3.0)]);
        assert!(matches!(
            BookOrders::from(vec![BookOrder::aggregate(1.0)]).0,
            Repr::One(_)
        ));
        assert!(BookOrders::default().is_empty());
    }

    fn ids(orders: &BookOrders) -> Vec<&str> {
        orders
            .iter()
            .map(|order| order.order_id.as_ref().unwrap().as_str())
            .collect()
    }

    #[test]
    fn a_copy_shares_its_orders_until_one_side_changes_them() {
        let mut changed = orders(&["a", "b"]);
        let copy = changed.clone();
        assert!(shares_orders(&changed, &copy));

        changed[0].quantity = 2.0;

        assert!(!shares_orders(&changed, &copy));
        assert_eq!(copy[0].quantity, 1.0);
        assert_eq!(changed[0].quantity, 2.0);
    }

    #[test]
    fn push_retain_and_append_leave_a_copy_unchanged() {
        let mut changed = orders(&["a", "b"]);
        let copy = changed.clone();

        changed.push(BookOrder::new("c", 1.0));
        changed.retain(|order| order.order_id.as_ref().unwrap().as_str() != "a");
        let mut later = orders(&["d"]);
        changed.append(&mut later);

        assert_eq!(ids(&changed), ["b", "c", "d"]);
        assert!(later.is_empty());
        assert_eq!(ids(&copy), ["a", "b"]);
    }

    #[test]
    fn retaining_every_order_keeps_the_shared_orders() {
        let mut kept = orders(&["a", "b"]);
        let copy = kept.clone();

        kept.retain(|_| true);

        assert!(shares_orders(&kept, &copy));
    }

    #[test]
    fn formats_and_serializes_like_a_vec() {
        let vec = vec![BookOrder::new("a", 1.0)];
        let orders = BookOrders::from(vec.clone());

        assert_eq!(orders, vec);
        assert_eq!(format!("{orders:?}"), format!("{vec:?}"));
        assert_eq!(
            serde_json::to_string(&orders).unwrap(),
            serde_json::to_string(&vec).unwrap()
        );
        assert_eq!(
            serde_json::from_str::<BookOrders>(&serde_json::to_string(&vec).unwrap()).unwrap(),
            orders
        );
    }
}
