#include <math.h>

struct Point {
    double x;
    double y;
};

struct Shape {
    struct Point center;
    int sides;
};

enum Kind { POLYGON, CIRCLE };

double distance_squared(struct Point a, struct Point b) {
    double dx = a.x - b.x;
    double dy = a.y - b.y;
    return dx * dx + dy * dy;
}

static int count_edges(struct Shape *shape) {
    return shape->sides;
}

int main(void) {
    struct Shape shape = {{{0.0, 0.0}}, 4};
    double d = distance_squared(shape.center, shape.center);
    (void)d;
    return count_edges(&shape);
}
