<?php

namespace Store;

interface OrderSource
{
    public function all(): array;
}

trait Timestamped
{
    public function stamp(): int
    {
        return time();
    }
}

class OrderRepository implements OrderSource
{
    use Timestamped;

    private array $orders = [];

    public function add(string $sku): void
    {
        $this->orders[] = $sku;
    }

    public function all(): array
    {
        return $this->orders;
    }
}

function make_repository(): OrderRepository
{
    return new OrderRepository();
}
