#include <string>
#include <utility>

namespace demo {

class Greeter {
public:
    Greeter(std::string prefix) : prefix_(std::move(prefix)) {}

    std::string greet(const std::string &name) const {
        return prefix_ + ", " + name;
    }

private:
    std::string prefix_;
};

struct Metrics {
    int calls;
};

int record(Metrics &metrics) {
    metrics.calls += 1;
    return metrics.calls;
}

}  // namespace demo
