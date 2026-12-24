
class C
{
    private object _l = new object();
    public void M()
    {
        lock (_l)
            Console.WriteLine("d");
    }
}