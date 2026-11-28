using System;
using System.Collections.Generic;
using System.Linq;

namespace Warehouse
{
    public interface IStockSource
    {
        decimal Value();
    }

    public record StockReceipt(string Sku, int Quantity);

    public struct Dimension
    {
        public decimal Width;
        public decimal Height;
    }

    public enum Availability { InStock, Backordered }

    public class InventoryService : IStockSource
    {
        public string Location { get; set; }

        private readonly Dictionary<string, int> _counts = new();

        public InventoryService(string location)
        {
            Location = location;
        }

        public decimal Value()
        {
            return _counts.Values.Sum();
        }

        public void Receive(string sku, int quantity)
        {
            _counts[sku] = quantity;
        }
    }
}
