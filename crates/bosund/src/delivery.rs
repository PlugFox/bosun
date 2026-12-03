//! Delivery cohorts shared by reflection and Telegram charts.

use bosun_api::DeliveryBucket;
use bosun_heat::{Delivery, Scope};
use bosun_store::{Error, Reader};

pub(crate) async fn read(reader: &Reader, scope: Scope<'_>) -> Result<Delivery, Error> {
    bosun_heat::read_delivery(reader, scope, bosun_queue::lint::acceptance_size).await
}

pub(crate) fn buckets(data: &Delivery, scope: Scope<'_>) -> Vec<DeliveryBucket> {
    crate::api::chart_bins(scope.from_ms, scope.to_ms)
        .into_iter()
        .map(|bin| DeliveryBucket {
            from_ms: bin.start,
            to_ms: bin.end,
            delivery: data.summary(bin),
        })
        .collect()
}
