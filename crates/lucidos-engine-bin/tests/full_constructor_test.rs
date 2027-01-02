#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/api_threads.rs"]
mod api_threads_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/scheduler.rs"]
mod scheduler_wiring;

#[path = "restore_constructor/recovered_compose_http_tests.rs"]
mod recovered_compose_http_tests;

mod core {
    mod snapshot {
        mod first_boot {
            mod tests {
                include!("restore_constructor/full_constructor_test.rs");
            }
        }
    }
}
