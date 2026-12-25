using System.Threading.Tasks;

class C
{
    void Goo()
    {
        Task<int> Test() => Bar();
    }

    Task<int> Bar() { return Task.FromResult(0); }
}